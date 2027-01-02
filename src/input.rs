//! The pure core of the TUI: how a key press, a paste or a worker message changes the [`App`].
//!
//! Nothing here touches the terminal, the database, the clipboard or the network. Each handler
//! updates the in-memory `App` and returns the I/O still to be done as [`Effect`]s. The shell
//! (`shell.rs`) carries those out and hands each result back to [`after`], which records it.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use crossterm::event::{Event, KeyCode, KeyEvent};
use tui_input::Input;
use tui_input::backend::crossterm::EventHandler;
use tui_textarea::CursorMove;
use uuid::Uuid;

use crate::app::{
    App, AuthForm, AuthTarget, CurrentScreen, Focus, HelpView, HistoryList, LiveNews, NodeType,
    Pending, PendingDelete, Purpose, SignIn, TreeSearch, UiMessage, Unlock, VisibleNode,
};
use crate::auth;
use crate::block_run::BlockRun;
use crate::body_files;
use crate::client_cert::Passphrase;
use crate::compare::{self, Comparison, Hidden};
use crate::cookies::{CookieError, CookieJar};
use crate::curl_export;
use crate::errors;
use crate::globals;
use crate::handler::{self, HandlerOutcome, Scope};
use crate::headers;
use crate::history::{self, HistoryEntry, HistoryKey};
use crate::importer;
use crate::json_filter::FilterError;
use crate::key_events;
use crate::keymap::{self, Action, Context};
use crate::live_socket::{Command, Ending, Happened, Phase, Session};
use crate::models::{
    ApiRequest, ApiResponse, BodyType, EnvVariable, Environment, Folder, HttpMethod, RequestBody,
};
use crate::mouse::{self, Do, Gesture, Mouse, Target};
use crate::prerequest::{self, Seen};
use crate::query;
use crate::remote::{self, Pane};
use crate::request_paths;
use crate::response_viewer::{FilterChange, ViewSwitch};
use crate::reuse;
use crate::save_name;
use crate::save_response::{self, Event as SaveEvent, SaveForm, Stage};
use crate::sign_in::{News, Prompt};
use crate::value_lists::{self, Turn, Variables};
use crate::variables;
use crate::vim::{self, apply_vim_style};

// -----------------------------------------
// Effects: I/O the shell performs for the core
// -----------------------------------------

/// One piece of I/O to perform, and what to do with its result.
#[derive(Debug)]
pub struct Effect {
    pub io: Io,
    pub then: Then,
}

/// The I/O itself.
#[derive(Debug)]
pub enum Io {
    /// Persist `app.root_collection`.
    SaveCollection,
    SaveEnvironment(Environment),
    /// Persist `app.cookie_jar`.
    SaveCookies,
    /// Persist `app.globals`, as this project's.
    SaveGlobals,
    CopyToClipboard(String),
    /// Copy `request` as a curl command with `env`'s values filled in and the jar's cookies
    /// that apply to it now (the clock is the shell's); `insecure` adds `-k`.
    CopyFilledCurl {
        request: Box<ApiRequest>,
        env: Option<Environment>,
        insecure: bool,
    },
    /// Hand a request to the network worker. Failing to do so is fatal: the worker is gone.
    SendRequest(Box<ApiRequest>, Option<Environment>),
    /// Have the network worker open the WebSocket `request` asks for, as the app's send
    /// `serial`, and hold it open; fatal on failure, as for a send.
    OpenSocket {
        serial: u64,
        request: Box<ApiRequest>,
        env: Option<Environment>,
    },
    /// Hand what the user asks of request `id`'s socket (send `serial`) to the network
    /// worker; fatal on failure, as for a send.
    SocketCommand {
        id: String,
        serial: u64,
        command: Command,
    },
    /// Have the network worker stop reading request `id`'s stream (send `serial`); fatal
    /// on failure, as for a send.
    StopStream {
        id: String,
        serial: u64,
    },
    /// Have the network worker run `pending`'s pre-request scripts, which see it as
    /// `seen`, from `globals`; failing to hand them over is fatal, as for a send.
    RunPreRequest {
        pending: Pending,
        seen: Box<Seen>,
        globals: Variables,
    },
    /// Add a response to a request's history.
    RecordHistory(HistoryKey, Box<HistoryEntry>),
    /// Read a request's history, for [`Then::ShowHistory`].
    LoadHistory(HistoryKey),
    /// Hand the terminal to the user's editor on `text`, written to a file ending in
    /// `.extension`, and read back what they saved, for [`Then::ReplaceText`].
    EditText {
        text: String,
        extension: &'static str,
    },
    /// Hand request `id`'s response handlers to the network worker, to run for `response`
    /// with `scope`, a snapshot. Failing to do so is fatal, as for `SendRequest`.
    RunHandlers {
        id: String,
        handlers: Vec<crate::models::Handler>,
        response: Box<ApiResponse>,
        scope: Scope,
    },
    /// Write `bytes` to the file at `path` (a leading `~/` is the home folder; a relative
    /// path is from the folder reqtuitui started in). A file already there is replaced only
    /// when `replace` is set; otherwise it is left alone and the result is [`Output::Exists`].
    WriteFile {
        path: String,
        bytes: Arc<[u8]>,
        replace: bool,
    },
    /// Have the terminal report the mouse to the app (`true`), or keep it for selecting
    /// text (`false`).
    CaptureMouse(bool),
    /// Open the web page at this address in the user's browser.
    OpenBrowser(String),
    /// Save `bytes`, a response's body, where a request's `>>` line says; the result is
    /// [`Output::Text`] with the path written, which may be a new `-N` name.
    SaveResponse {
        save: crate::models::SaveTo,
        bytes: Arc<[u8]>,
    },
}

/// What an [`Io`] read, for the [`Then`] that uses it; most read nothing.
#[derive(Debug, PartialEq)]
pub enum Output {
    Nothing,
    History(Vec<HistoryEntry>),
    Text(String),
    /// [`Io::WriteFile`] found a file at its path and left it alone.
    Exists,
    /// [`Io::SendRequest`] held the request: its environment's key wants a passphrase.
    Locked(crate::client_cert::Lock),
}

impl From<()> for Output {
    fn from(_: ()) -> Self {
        Output::Nothing
    }
}

/// How [`after`] records the result of an [`Io`].
#[derive(Debug)]
pub enum Then {
    /// Ignore the result: only for I/O whose failure is reported some other way.
    Nothing,
    /// Status `failed` followed by the error if the I/O fails; leave the status line
    /// as it is on success.
    ReportFailure { failed: &'static str },
    /// Status `ok` on success, `failed` followed by the error otherwise.
    Report { ok: String, failed: &'static str },
    /// On success select the new tree node `id` and show it; report like `Report`.
    SelectCreated {
        id: String,
        ok: &'static str,
        failed: &'static str,
    },
    /// On success add the saved environment to the list and make it active.
    AddEnvironment(Environment),
    /// Open the history popup on what [`Io::LoadHistory`] read, for the request filed
    /// `title`.
    ShowHistory { key: HistoryKey },
    /// Put the text [`Io::EditText`] read back into the text box; on failure keep the text
    /// it had and say why.
    ReplaceText(TextBox),
    /// Move the save popup on by how [`Io::WriteFile`] went: close it, ask before replacing
    /// a file, or say why the write failed.
    SavedResponse,
    /// Say where [`Io::SaveResponse`] saved request `id`'s response, or why it couldn't.
    SavedByRequest { id: String },
    /// After a Vim yank's copy to the system clipboard: say once that it failed. Where
    /// there is no clipboard, as over SSH, every delete would otherwise say so again.
    WarnClipboardOnce,
    /// After [`Io::SendRequest`]: ask for the key's passphrase if the send was held, to send
    /// the request again under the environment once it is typed.
    SentUnlessLocked(Box<ApiRequest>, Option<Environment>),
}

impl Io {
    /// Whether the I/O hands the terminal to another program, after which the screen must
    /// be drawn again whole.
    pub fn takes_the_terminal(&self) -> bool {
        matches!(self, Io::EditText { .. })
    }
}

impl Effect {
    fn new(io: Io, then: Then) -> Self {
        Self { io, then }
    }

    fn report(io: Io, ok: impl Into<String>, failed: &'static str) -> Self {
        Self::new(
            io,
            Then::Report {
                ok: ok.into(),
                failed,
            },
        )
    }
}

/// Records the result of an effect's I/O in the app.
pub fn after(app: &mut App, then: Then, result: Result<Output, String>) {
    match then {
        Then::Nothing => {}
        Then::ReportFailure { failed } => report_failure(app, failed, result),
        Then::Report { ok, failed } => report(app, &ok, failed, result),
        Then::SavedResponse => saved_response(app, result),
        Then::SavedByRequest { id } => saved_by_request(app, &id, result),
        Then::WarnClipboardOnce => warn_clipboard_once(app, result),
        then => take_result(app, then, result),
    }
}

/// Puts what the I/O returned into the app: a node, an environment, history or text.
fn take_result(app: &mut App, then: Then, result: Result<Output, String>) {
    match then {
        Then::SelectCreated { id, ok, failed } => select_created(app, &id, ok, failed, result),
        Then::AddEnvironment(env) => add_environment(app, env, result.map(drop)),
        Then::ShowHistory { key } => show_history(app, key, result),
        Then::ReplaceText(text_box) => replace_text(app, text_box, result),
        Then::SentUnlessLocked(request, env) => sent_unless_locked(app, request, env, result),
        _ => {}
    }
}

/// Opens the passphrase popup for `request` if its send was held for its environment's key,
/// forgetting the passphrase the app had for that environment, which is wrong.
fn sent_unless_locked(
    app: &mut App,
    request: Box<ApiRequest>,
    env: Option<Environment>,
    result: Result<Output, String>,
) {
    if let Ok(Output::Locked(lock)) = result {
        // A socket held for the key never opened; the send after the passphrase opens one.
        app.sockets.remove(&request.id);
        remember_passphrase(app, &lock.environment, None);
        app.unlock = Some(Unlock {
            lock,
            passphrase: Input::default(),
            request,
            env,
        });
    }
}

/// Keeps `passphrase` as the key passphrase of the environment `name`, in memory only.
fn remember_passphrase(app: &mut App, name: &str, passphrase: Option<Passphrase>) {
    let certs = (app.environments.iter_mut())
        .filter(|env| env.name == name)
        .filter_map(|env| env.client_certificate.as_mut());
    for cert in certs {
        cert.passphrase = passphrase.clone();
    }
}

/// Sends `request` under `env`, unless the shell finds its key locked: a WebSocket request
/// opens its socket and holds it open, any other goes out as one exchange.
fn send_effect(app: &mut App, request: Box<ApiRequest>, env: Option<Environment>) -> Effect {
    let io = match request.method {
        HttpMethod::WEBSOCKET => open_socket(app, request.clone(), env.clone()),
        _ => Io::SendRequest(request.clone(), env.clone()),
    };
    Effect::new(io, Then::SentUnlessLocked(request, env))
}

/// Sends the held request again with the passphrase typed, which the app keeps for its
/// environment until it closes.
fn unlock_key(app: &mut App) -> Vec<Effect> {
    let Some(unlock) = app.unlock.take() else {
        return vec![];
    };
    let passphrase = Passphrase::new(unlock.passphrase.value());
    remember_passphrase(app, &unlock.lock.environment, Some(passphrase.clone()));
    let env = unlock.env.map(|mut env| {
        if let Some(cert) = env.client_certificate.as_mut() {
            cert.passphrase = Some(passphrase);
        }
        env
    });
    vec![send_effect(app, unlock.request, env)]
}

/// Drops the held request, saying it was not sent and why.
fn cancel_unlock(app: &mut App) -> Vec<Effect> {
    if let Some(unlock) = app.unlock.take() {
        app.pending_saves.remove(&unlock.request.id);
        // The block that sent it stops: the requests after it would ask for the same key.
        let id = &unlock.request.id;
        if app.block_run.as_ref().is_some_and(|run| run.waits_for(id)) {
            end_block(app);
        }
        set_status(app, not_unlocked(&unlock.lock));
    }
    vec![]
}

/// The status line when a send is dropped at the passphrase popup.
fn not_unlocked(lock: &crate::client_cert::Lock) -> String {
    format!(
        "❌ Not sent: the {:?} environment's key {:?} needs its passphrase",
        lock.environment,
        lock.file_name()
    )
}

/// Shows what `news` says of the sign-in a request waits for.
fn sign_in_news(app: &mut App, news: News) {
    match news {
        News::Asked(ask) => {
            app.sign_in = Some(SignIn {
                ask,
                pasted: Input::default(),
                note: None,
            });
        }
        News::Note(why) => {
            if let Some(open) = app.sign_in.as_mut() {
                open.note = Some(why);
            }
        }
        News::Done => app.sign_in = None,
    }
}

/// Hands the address pasted to the sign-in that waits for it; with none, opens the page to
/// sign in on.
fn sign_in(app: &mut App) -> Vec<Effect> {
    let Some(open) = app.sign_in.as_mut() else {
        return vec![];
    };
    let pasted = std::mem::take(&mut open.pasted);
    if pasted.value().trim().is_empty() {
        let page = Io::OpenBrowser(open.ask.prompt.url().to_string());
        return vec![Effect::report(
            page,
            "Opened the sign-in page in your browser.",
            "❌ Browser",
        )];
    }
    // Err: the sign-in is over, and the news that closes the popup is on its way.
    open.ask.pasted.send(pasted.value().to_string()).ok();
    vec![]
}

/// Copies the address of the page to sign in on.
fn copy_sign_in_address(app: &mut App) -> Vec<Effect> {
    let url = app.sign_in.as_ref().map(|open| open.ask.prompt.url());
    let copy = url.map(|url| Io::CopyToClipboard(url.to_string()));
    copy.map(|copy| Effect::report(copy, "Copied the sign-in address.", "❌ Clipboard"))
        .into_iter()
        .collect()
}

/// Calls the sign-in off, which fails the request that waits for it. The block that sent it
/// stops: the requests after it would ask for the same one.
fn cancel_sign_in(app: &mut App) -> Vec<Effect> {
    if let Some(open) = app.sign_in.take() {
        let waits = |run: &&mut BlockRun| run.waits_for(&open.ask.request);
        if let Some(run) = app.block_run.as_mut().filter(waits) {
            run.finish(Err("the sign-in was cancelled".into()));
            end_block(app);
        }
    }
    vec![]
}

fn warn_clipboard_once(app: &mut App, result: Result<Output, String>) {
    if let Err(e) = result
        && !app.vim_clipboard_warned
    {
        app.vim_clipboard_warned = true;
        set_status(
            app,
            format!(
                "❗ Vim's p still pastes what you yank, but the system clipboard is out of reach: {e}"
            ),
        );
    }
}

/// Puts the editor's text into `text_box`, or says why it is kept as it was.
fn replace_text(app: &mut App, text_box: TextBox, result: Result<Output, String>) {
    match result {
        Ok(Output::Text(text)) => {
            let url = app.url_input.value().to_string();
            let params = app.params_input.lines().to_vec();
            *text_area(app, text_box) = tui_textarea::TextArea::from(text.lines());
            // Edited params rewrite the URL, as typing in the pane does.
            sync_query(app, &url, &params);
            set_status(app, "📝 Edited in your editor. (Ctrl+S to save)");
        }
        Ok(_) => {}
        Err(e) => set_status(app, format!("❌ Not edited, the text is kept: {e}")),
    }
}

/// Opens the history popup on `entries`, newest first, or says there are none.
fn show_history(app: &mut App, key: HistoryKey, result: Result<Output, String>) {
    match result {
        Err(e) => set_status(app, format!("❌ History not read: {e}")),
        Ok(Output::History(entries)) if !entries.is_empty() => {
            app.history_list = Some(HistoryList {
                key,
                entries,
                selected: 0,
            })
        }
        Ok(_) => set_status(app, format!("📜 No history for '{}' yet.", key.name)),
    }
}

fn report_failure<T>(app: &mut App, failed: &str, result: Result<T, String>) {
    if let Err(e) = result {
        set_status(app, format!("{failed}: {e}"));
    }
}

fn report<T>(app: &mut App, ok: &str, failed: &str, result: Result<T, String>) {
    let message = match result {
        Ok(_) => ok.to_string(),
        Err(e) => format!("{failed}: {e}"),
    };
    set_status(app, message);
}

/// Reports how creating node `id` went, selecting it when it worked.
fn select_created(app: &mut App, id: &str, ok: &str, failed: &str, result: Result<Output, String>) {
    if result.is_ok() {
        select_node(app, id);
    }
    report(app, ok, failed, result);
}

fn select_node(app: &mut App, id: &str) {
    if let Some(idx) = app.get_visible_nodes().iter().position(|n| n.id == id) {
        app.selected_node_idx = idx;
    }
    app.sync_ui_to_selected_node();
}

fn add_environment(app: &mut App, env: Environment, result: Result<(), String>) {
    if let Err(e) = result {
        set_status(app, format!("❌ Failed to save environment: {e}"));
        return;
    }
    set_status(app, "🌍 New environment created!");
    app.environments.push(env);
    app.active_env_idx = Some(app.environments.len() - 1);
}

// -----------------------------------------
// Key presses
// -----------------------------------------

/// Something the user did at the terminal that the app acts on.
#[derive(Debug, Clone, PartialEq)]
pub enum UserInput {
    Key(KeyEvent),
    /// Text pasted into the terminal, whole: bracketed paste delivers it as one event
    /// instead of as keystrokes.
    Paste(String),
    /// A click or a turn of the wheel.
    Mouse(Mouse),
}

/// Applies one key press or paste.
pub fn handle(app: &mut App, input: UserInput) -> Vec<Effect> {
    let url = app.url_input.value().to_string();
    let params = app.params_input.lines().to_vec();
    let query = search_text(app);
    let effects = match input {
        UserInput::Key(key) => step(app, key),
        UserInput::Paste(text) => paste(app, &text),
        UserInput::Mouse(mouse) => mouse_input(app, mouse),
    };
    sync_query(app, &url, &params);
    if app.tree_search.is_some() && search_text(app) != query {
        select_first_found(app);
    }
    effects
}

/// Brings the URL and the Params pane back in step after an edit to either, given both as
/// they were before it.
fn sync_query(app: &mut App, url: &str, params: &[String]) {
    let now = app.url_input.value().to_string();
    match query::sync((url, &now), (params, app.params_input.lines())) {
        query::Sync::Url(url) => app.url_input = tui_input::Input::new(url),
        query::Sync::Params(lines) => app.params_input = tui_textarea::TextArea::new(lines),
        query::Sync::None => {}
    }
}

/// The open search's text, typed or pasted; `None` while it is closed.
fn search_text(app: &App) -> Option<String> {
    Some(app.tree_search.as_ref()?.query.value().to_string())
}

type KeyHandler = fn(&mut App, KeyEvent) -> Vec<Effect>;
type ActionHandler = fn(&mut App) -> Vec<Effect>;
/// An open popup: whether it is open, the keymap context of its keys, and where pasted text
/// goes in it.
type Popup = (fn(&App) -> bool, Context, Option<PasteInto>);

/// Open popups take every key and every paste. When several are open, the first in this
/// list wins.
const POPUPS: &[Popup] = &[
    (|app| app.help.is_some(), Context::Help, None),
    (
        |app| app.tree_search.is_some(),
        Context::TreeSearch,
        Some(PasteInto::Line(TextLine::TreeSearch)),
    ),
    (
        |app| app.cookie_popup_open,
        Context::CookieJar,
        Some(PasteInto::Lines(TextBox::CookieJar)),
    ),
    (
        |app| app.import_popup_open,
        Context::Import,
        Some(PasteInto::Lines(TextBox::Import)),
    ),
    (
        |app| app.new_env_popup_open,
        Context::NewEnvironment,
        Some(PasteInto::Line(TextLine::NewEnvironment)),
    ),
    (
        |app| app.env_var_popup_open,
        Context::Variables,
        Some(PasteInto::Lines(TextBox::Variables)),
    ),
    (|app| app.env_popup_open, Context::Environments, None),
    (
        |app| app.rename_popup_open,
        Context::Rename,
        Some(PasteInto::Line(TextLine::Rename)),
    ),
    (
        |app| app.response_viewer.is_filtering(),
        Context::FilterLine,
        Some(PasteInto::Line(TextLine::Filter)),
    ),
    (
        |app| app.message_line.is_some(),
        Context::MessageLine,
        Some(PasteInto::Line(TextLine::Message)),
    ),
    // Before the history, which stays open under it.
    (|app| app.comparison.is_some(), Context::Comparison, None),
    (|app| app.history_list.is_some(), Context::History, None),
    (|app| app.globals_view.is_some(), Context::Globals, None),
    (
        |app| app.auth_form.is_some(),
        Context::Auth,
        Some(PasteInto::Line(TextLine::AuthField)),
    ),
    (
        |app| app.pending_delete.is_some(),
        Context::ConfirmDelete,
        None,
    ),
    (
        |app| saving(app, Stage::Naming),
        Context::SaveResponse,
        Some(PasteInto::Line(TextLine::SavePath)),
    ),
    (
        |app| saving(app, Stage::ConfirmingOverwrite),
        Context::ConfirmOverwrite,
        None,
    ),
    (
        |app| app.unlock.is_some(),
        Context::KeyPassphrase,
        Some(PasteInto::Line(TextLine::Passphrase)),
    ),
    (
        |app| app.sign_in.is_some(),
        Context::SignIn,
        Some(PasteInto::Line(TextLine::SignInAddress)),
    ),
];

/// Whether the save popup is open at `stage`.
fn saving(app: &App, stage: Stage) -> bool {
    app.save_form
        .as_ref()
        .is_some_and(|form| form.stage == stage)
}

/// The keymap context of the focused pane.
const PANES: &[(Focus, Context)] = &[
    (Focus::Sidebar, Context::Sidebar),
    (Focus::UrlBar, Context::UrlBar),
    (Focus::ParamsEditor, Context::Editor),
    (Focus::HeadersEditor, Context::Editor),
    (Focus::BodyEditor, Context::Editor),
    (Focus::Response, Context::Response),
];

/// Where keys go now: the open popup (or help), else the focused pane.
fn place(app: &App) -> Context {
    match POPUPS.iter().find(|(is_open, ..)| is_open(app)) {
        Some((_, context, _)) => *context,
        None => PANES
            .iter()
            .find(|(focus, _)| *focus == app.focus)
            .map_or(Context::Sidebar, |(_, context)| *context),
    }
}

/// Applies one key press: what the keymap binds it to where it was pressed, else typing in
/// that place's text field, if it has one.
pub fn step(app: &mut App, key: KeyEvent) -> Vec<Effect> {
    let place = place(app);
    match app.keymap.action(&keymap::layers(place), key) {
        Some(action) => run(app, action),
        None => type_key(
            app,
            place,
            key_events::typed(key, key_events::ALTGR_IS_CTRL_ALT),
        ),
    }
}

/// Does what `mouse` does where it was, as [`mouse::plan`] says: the actions a key runs,
/// and focusing, selecting and placing the cursor as the keys do. Nothing while the mouse
/// is off, or while a popup, a search or filter line or a zoomed editor has the keys: the
/// panes under them are not where they were drawn, or not shown at all.
fn mouse_input(app: &mut App, mouse: Mouse) -> Vec<Effect> {
    let Some(target) = mouse::hit(&app.areas, mouse.at).filter(|_| takes_the_mouse(app)) else {
        return vec![];
    };
    let target = beyond_the_list(app, target);
    let double = clicked_twice(app, target, mouse);
    mouse::plan(target, mouse.gesture, double)
        .into_iter()
        .flat_map(|step| mouse_step(app, step))
        .collect()
}

/// Whether clicks and the wheel act now: the mouse is on and only the panes are shown.
fn takes_the_mouse(app: &App) -> bool {
    app.mouse && !app.zoom_editor_open && !POPUPS.iter().any(|(is_open, ..)| is_open(app))
}

/// `target`, with a sidebar row below the last one as the sidebar itself, so a double click
/// there opens nothing.
fn beyond_the_list(app: &App, target: Target) -> Target {
    match target {
        Target::Row(row) if row >= app.get_visible_nodes().len() => {
            Target::Pane(Focus::Sidebar, None)
        }
        target => target,
    }
}

/// Whether `mouse` is the second click of a double click on a sidebar row; any other click
/// starts afresh.
fn clicked_twice(app: &mut App, target: Target, mouse: Mouse) -> bool {
    let (double, last) = match (mouse.gesture, target) {
        (Gesture::Click, Target::Row(row)) => mouse::double_click(app.last_click, row, mouse.ms),
        (Gesture::Click, _) => (false, None),
        _ => (false, app.last_click),
    };
    app.last_click = last;
    double
}

/// Does one step of a mouse plan.
fn mouse_step(app: &mut App, step: Do) -> Vec<Effect> {
    match step {
        Do::Focus(focus) => app.focus = focus,
        Do::Select(row) => select_row(app, row),
        Do::PlaceCursor(column, row) => place_cursor(app, column, row),
        Do::Run(action) => return run(app, action),
    }
    vec![]
}

/// Selects row `row` of the sidebar, as moving there with the keys does; [`beyond_the_list`]
/// has made sure the row exists. The row already selected is left alone, since showing it
/// afresh would drop the edits not yet saved.
fn select_row(app: &mut App, row: usize) {
    if row != app.selected_node_idx {
        app.selected_node_idx = row;
        app.sync_ui_to_selected_node();
    }
}

/// Puts the focused text field's cursor at the cell (`column`, `row`) of what it shows,
/// or as near as its text allows. Wide characters count as one cell.
fn place_cursor(app: &mut App, column: u16, row: u16) {
    match app.focus {
        Focus::UrlBar => {
            let url = std::mem::take(&mut app.url_input);
            app.url_input = url.with_cursor(usize::from(column));
        }
        _ => {
            let editor = focused_editor(app);
            // The editor shows its text from a scrolled-to line, which it keeps to itself:
            // moving the cursor to the top and back into view lands on that line.
            editor.move_cursor(CursorMove::Jump(0, 0));
            editor.move_cursor(CursorMove::InViewport);
            let (top, left) = editor.cursor();
            let to =
                |start: usize, by: u16| u16::try_from(start).unwrap_or(u16::MAX).saturating_add(by);
            editor.move_cursor(CursorMove::Jump(to(top, row), to(left, column)));
        }
    }
}

/// Does `action`.
fn run(app: &mut App, action: Action) -> Vec<Effect> {
    match ACTIONS.iter().find(|(a, _)| *a == action) {
        Some((_, handle)) => handle(app),
        None => vec![],
    }
}

/// Types `key` into the text field of `place`; places without one ignore it.
fn type_key(app: &mut App, place: Context, key: KeyEvent) -> Vec<Effect> {
    match TYPING.iter().find(|(context, _)| *context == place) {
        Some((_, handle)) => handle(app, key),
        None => vec![],
    }
}

/// The text field of each place that has one, for the keys the keymap leaves unbound.
const TYPING: &[(Context, KeyHandler)] = &[
    (Context::UrlBar, |app, key| {
        app.url_input.handle_event(&Event::Key(key));
        vec![]
    }),
    (Context::Editor, editor_key),
    (Context::FilterLine, filter_line_key),
    (Context::MessageLine, message_line_key),
    (Context::TreeSearch, |app, key| {
        if let Some(search) = app.tree_search.as_mut() {
            search.query.handle_event(&Event::Key(key));
        }
        vec![]
    }),
    (Context::NewEnvironment, |app, key| {
        app.new_env_input.handle_event(&Event::Key(key));
        vec![]
    }),
    (Context::Variables, |app, key| {
        app.env_var_input.input(key);
        vec![]
    }),
    (Context::CookieJar, |app, key| {
        app.cookie_input.input(key);
        vec![]
    }),
    (Context::Import, |app, key| {
        app.import_input.input(key);
        vec![]
    }),
    (Context::Rename, |app, key| {
        app.rename_input.handle_event(&Event::Key(key));
        vec![]
    }),
    (Context::Auth, |app, key| {
        if let Some(form) = app.auth_form.as_mut() {
            type_in_field(form, key);
        }
        vec![]
    }),
    (Context::SaveResponse, |app, key| {
        if let Some(form) = app.save_form.as_mut() {
            form.path.handle_event(&Event::Key(key));
        }
        vec![]
    }),
    (Context::KeyPassphrase, |app, key| {
        if let Some(unlock) = app.unlock.as_mut() {
            unlock.passphrase.handle_event(&Event::Key(key));
        }
        vec![]
    }),
    (Context::SignIn, |app, key| {
        if let Some(field) = text_line(app, TextLine::SignInAddress) {
            field.handle_event(&Event::Key(key));
        }
        vec![]
    }),
];

/// What each action of the keymap does.
const ACTIONS: &[(Action, ActionHandler)] = &[
    (Action::Quit, |app| {
        app.current_screen = CurrentScreen::Exiting;
        vec![]
    }),
    (Action::ToggleHelp, toggle_help),
    (Action::ToggleMouse, toggle_mouse),
    (Action::CloseHelp, |app| {
        app.help = None;
        vec![]
    }),
    (Action::HelpDown, |app| scroll_help(app, 1)),
    (Action::HelpUp, |app| scroll_help(app, -1)),
    (Action::CycleFocus, cycle_focus),
    (Action::Send, send_selected),
    (Action::NewRequest, new_request),
    (Action::NewFolder, new_folder),
    (Action::Save, save_selected),
    (Action::OpenEnvironments, open_env_popup),
    (Action::OpenCookies, open_cookies),
    (Action::OpenImport, open_import),
    (Action::CycleMethod, cycle_method),
    (Action::CycleBodyType, cycle_body_type),
    (Action::Rename, open_rename),
    (Action::CopyResponse, copy_response),
    (Action::OpenSaveResponse, open_save_response),
    (Action::UnlockKey, unlock_key),
    (Action::CancelUnlock, cancel_unlock),
    (Action::SignIn, sign_in),
    (Action::CopySignInAddress, copy_sign_in_address),
    (Action::CancelSignIn, cancel_sign_in),
    (Action::WriteResponse, write_response),
    (Action::Overwrite, write_response),
    (Action::KeepFile, |app| move_save(app, SaveEvent::Keep)),
    (Action::CloseSaveResponse, |app| {
        move_save(app, SaveEvent::Cancel)
    }),
    (Action::ToggleZoom, toggle_zoom),
    (Action::FormatBody, format_body),
    (Action::ToggleVim, toggle_vim),
    (Action::EditExternally, edit_externally),
    (Action::ScrollUp, |app| {
        app.response_viewer.scroll_up(3);
        vec![]
    }),
    (Action::ScrollDown, |app| {
        app.response_viewer.scroll_down(3);
        vec![]
    }),
    (Action::OpenTreeSearch, open_tree_search),
    (Action::PickSearchResult, pick_search_result),
    (Action::CancelTreeSearch, cancel_tree_search),
    (Action::SelectNext, |app| {
        select_next(app);
        vec![]
    }),
    (Action::SelectPrevious, |app| {
        select_previous(app);
        vec![]
    }),
    (Action::Activate, activate_selected),
    (Action::AskToDelete, |app| {
        ask_to_delete_selected(app);
        vec![]
    }),
    (Action::EditUrl, |app| {
        app.focus = Focus::UrlBar;
        vec![]
    }),
    (Action::OpenHistory, open_history),
    (Action::OpenAuth, |app| {
        open_auth_form(app);
        vec![]
    }),
    (Action::CopyCurl, |app| copy_as_curl(app, Values::Kept)),
    (Action::CopyCurlFilled, |app| {
        copy_as_curl(app, Values::Filled)
    }),
    (Action::LeaveUrlBar, |app| {
        leave_editor(app);
        vec![]
    }),
    (Action::CommitUrl, |app| {
        commit_url(app);
        app.focus = Focus::Sidebar;
        vec![]
    }),
    (Action::EditorEscape, |app| {
        editor_key(app, KeyEvent::from(KeyCode::Esc))
    }),
    (Action::TreeDown, |app| {
        app.response_viewer.move_selection(1);
        vec![]
    }),
    (Action::TreeUp, |app| {
        app.response_viewer.move_selection(-1);
        vec![]
    }),
    (Action::Fold, |app| {
        app.response_viewer.toggle_fold();
        vec![]
    }),
    (Action::SwitchView, |app| {
        switch_response_view(app);
        vec![]
    }),
    (Action::OpenFilter, |app| {
        app.response_viewer.open_filter_line();
        vec![]
    }),
    (Action::BackToSidebar, |app| {
        app.focus = Focus::Sidebar;
        vec![]
    }),
    (Action::ApplyFilter, |app| {
        let change = app.response_viewer.apply_filter_line();
        filter_closed(app, change)
    }),
    (Action::OpenMessageLine, open_message_line),
    (Action::CloseSocket, close_socket),
    (Action::SendMessage, send_message),
    (Action::CancelMessage, |app| {
        app.message_line = None;
        vec![]
    }),
    (Action::CancelFilter, |app| {
        let change = Ok(app.response_viewer.cancel_filter_line());
        filter_closed(app, change)
    }),
    (Action::EnvironmentDown, |app| {
        app.env_popup_selected_idx = (app.env_popup_selected_idx + 1).min(app.environments.len());
        vec![]
    }),
    (Action::EnvironmentUp, |app| {
        app.env_popup_selected_idx = app.env_popup_selected_idx.saturating_sub(1);
        vec![]
    }),
    (Action::ChooseEnvironment, |app| {
        choose_environment(app);
        vec![]
    }),
    (Action::OpenNewEnvironment, |app| {
        open_new_env_popup(app);
        vec![]
    }),
    (Action::OpenVariables, |app| {
        open_env_var_popup(app);
        vec![]
    }),
    (Action::ToggleCertChecks, toggle_cert_checks),
    (Action::CloseEnvironments, |app| {
        app.env_popup_open = false;
        vec![]
    }),
    (Action::AddEnvironment, add_new_environment),
    (Action::CloseNewEnvironment, |app| {
        app.new_env_popup_open = false;
        vec![]
    }),
    (Action::SaveVariables, save_variables),
    (Action::CloseVariables, |app| {
        app.env_var_popup_open = false;
        vec![]
    }),
    (Action::SaveCookies, save_cookies),
    (Action::CloseCookies, |app| {
        app.cookie_popup_open = false;
        vec![]
    }),
    (Action::ImportCurl, import_curl),
    (Action::CloseImport, |app| {
        app.import_popup_open = false;
        vec![]
    }),
    (Action::ConfirmRename, |app| {
        app.rename_popup_open = false;
        rename_selected(app)
    }),
    (Action::CloseRename, |app| {
        app.rename_popup_open = false;
        vec![]
    }),
    (Action::HistoryDown, |app| move_in_history(app, 1)),
    (Action::HistoryUp, |app| move_in_history(app, -1)),
    (Action::ShowPastResponse, |app| {
        show_past_response(app);
        vec![]
    }),
    (Action::CompareResponses, |app| {
        compare_responses(app);
        vec![]
    }),
    (Action::ComparisonDown, |app| move_in_comparison(app, 1)),
    (Action::ComparisonUp, |app| move_in_comparison(app, -1)),
    (Action::ComparisonPageDown, |app| {
        move_in_comparison(app, 10)
    }),
    (Action::ComparisonPageUp, |app| move_in_comparison(app, -10)),
    (Action::HideField, |app| {
        hide_field(app);
        vec![]
    }),
    (Action::ShowHiddenFields, |app| {
        show_hidden_fields(app);
        vec![]
    }),
    (Action::CloseComparison, |app| {
        app.comparison = None;
        vec![]
    }),
    (Action::CloseHistory, |app| {
        app.history_list = None;
        vec![]
    }),
    (Action::OpenGlobals, open_globals),
    (Action::GlobalsDown, |app| move_in_globals(app, 1)),
    (Action::GlobalsUp, |app| move_in_globals(app, -1)),
    (Action::DeleteGlobal, delete_global),
    (Action::ClearGlobals, clear_globals),
    (Action::CloseGlobals, |app| {
        app.globals_view = None;
        vec![]
    }),
    (Action::AuthUp, |app| auth_arrow(app, KeyCode::Up)),
    (Action::AuthDown, |app| auth_arrow(app, KeyCode::Down)),
    (Action::AuthLeft, |app| auth_arrow(app, KeyCode::Left)),
    (Action::AuthRight, |app| auth_arrow(app, KeyCode::Right)),
    (Action::SetAuth, set_auth),
    (Action::CloseAuth, |app| {
        app.auth_form = None;
        vec![]
    }),
    (Action::Delete, |app| match app.pending_delete.take() {
        Some(pending) => delete(app, pending),
        None => vec![],
    }),
    (Action::KeepNode, |app| {
        if let Some(pending) = app.pending_delete.take() {
            set_status(app, format!("Kept {}.", pending.what));
        }
        vec![]
    }),
];

/// Opens the help on the keys of the place it was asked from, or closes it.
fn toggle_help(app: &mut App) -> Vec<Effect> {
    app.help = match app.help {
        Some(_) => None,
        None => Some(HelpView {
            layers: keymap::layers(place(app)),
            scroll: 0,
        }),
    };
    vec![]
}

/// Scrolls the help by `lines`, staying between its first line and its last.
fn scroll_help(app: &mut App, lines: i16) -> Vec<Effect> {
    let keymap = &app.keymap;
    if let Some(help) = app.help.as_mut() {
        let last = keymap.help_height(&help.layers).saturating_sub(1);
        help.scroll = help.scroll.saturating_add_signed(lines).min(last);
    }
    vec![]
}

/// Moves the history list's selection by `rows`, staying in the list.
fn move_in_history(app: &mut App, rows: isize) -> Vec<Effect> {
    if let Some(list) = app.history_list.as_mut() {
        let last = list.entries.len().saturating_sub(1);
        list.selected = list.selected.saturating_add_signed(rows).min(last);
    }
    vec![]
}

/// Opens the comparison of the response selected in the history popup with the newest one,
/// or, for the newest, with the one before it.
fn compare_responses(app: &mut App) {
    let Some(list) = &app.history_list else {
        return;
    };
    let Some((older, newer)) = compare::pair(list.selected, list.entries.len()) else {
        return set_status(app, "📜 Nothing to compare with: one response is kept.");
    };
    let entry = |at: usize| list.entries[at].clone();
    let hidden = app.hidden_fields.get(&list.key).cloned();
    let comparison = Comparison::new(entry(older), entry(newer), &hidden.unwrap_or_default());
    app.comparison = Some(comparison);
}

/// Moves the comparison popup's cursor by `rows`.
fn move_in_comparison(app: &mut App, rows: isize) -> Vec<Effect> {
    if let Some(comparison) = app.comparison.as_mut() {
        comparison.move_by(rows);
    }
    vec![]
}

/// Hides the selected change's field from the request's comparisons, this one included.
fn hide_field(app: &mut App) {
    let (Some(list), Some(comparison)) = (&app.history_list, app.comparison.as_mut()) else {
        return;
    };
    let Some(change) = comparison.changes.get(comparison.selected) else {
        return;
    };
    let Some(field) = change.field.clone() else {
        return set_status(app, "A line of text can't be hidden, only a field.");
    };
    let hidden = app.hidden_fields.entry(list.key.clone()).or_default();
    hidden.insert(field.clone());
    comparison.hide(hidden);
    set_status(app, format!("🙈 {field} is hidden. X shows hidden fields."));
}

/// Shows the request's hidden fields again.
fn show_hidden_fields(app: &mut App) {
    let (Some(list), Some(comparison)) = (&app.history_list, app.comparison.as_mut()) else {
        return;
    };
    app.hidden_fields.remove(&list.key);
    comparison.hide(&Hidden::new());
    set_status(app, "Every field is compared again.");
}

/// Opens the globals popup, or says there are none to show.
fn open_globals(app: &mut App) -> Vec<Effect> {
    match app.globals.is_empty() {
        true => set_status(app, "No globals are set.".to_string()),
        false => app.globals_view = Some(globals::GlobalsView::default()),
    }
    vec![]
}

/// Moves the globals popup's cursor by `rows`.
fn move_in_globals(app: &mut App, rows: isize) -> Vec<Effect> {
    if let Some(view) = app.globals_view {
        app.globals_view = Some(globals::moved(view, rows, app.globals.len()));
    }
    vec![]
}

/// Deletes the global on the popup's row, closing the popup once none is left.
fn delete_global(app: &mut App) -> Vec<Effect> {
    let Some(view) = app.globals_view else {
        return vec![];
    };
    let (gone, view) = globals::delete(&mut app.globals, view);
    app.globals_view = (!app.globals.is_empty()).then_some(view);
    let cleared: Vec<String> = gone.into_iter().collect();
    globals_saved(app, &cleared)
}

/// Deletes every global, closing the popup.
fn clear_globals(app: &mut App) -> Vec<Effect> {
    let cleared: Vec<String> = std::mem::take(&mut app.globals).into_keys().collect();
    app.globals_view = None;
    globals_saved(app, &cleared)
}

/// Saves the globals once `cleared` are deleted, saying so when the save is done.
fn globals_saved(app: &mut App, cleared: &[String]) -> Vec<Effect> {
    let message = globals::cleared(cleared);
    match cleared.is_empty() {
        true => {
            set_status(app, message);
            vec![]
        }
        false => vec![Effect::report(Io::SaveGlobals, message, GLOBALS_NOT_SAVED)],
    }
}

/// The start of the status line when the globals could not be saved.
const GLOBALS_NOT_SAVED: &str = "❌ Globals not saved";

/// The save of the globals after a script or handler changed them, if it did.
fn save_changed_globals(changes: &[handler::GlobalChange]) -> Option<Effect> {
    (!changes.is_empty()).then(|| {
        Effect::new(
            Io::SaveGlobals,
            Then::ReportFailure {
                failed: GLOBALS_NOT_SAVED,
            },
        )
    })
}

/// Passes an arrow key to the auth form.
///
/// Up and Down move between rows; on the kind row Left and Right change the kind, and in a
/// field they move the cursor.
fn auth_arrow(app: &mut App, code: KeyCode) -> Vec<Effect> {
    if let Some(form) = app.auth_form.as_mut() {
        edit_auth_form(form, KeyEvent::from(code));
    }
    vec![]
}

/// A key typed on the filter line, which takes every key while it is open; `Enter` and
/// `Esc` are the keymap's.
fn filter_line_key(app: &mut App, key: KeyEvent) -> Vec<Effect> {
    if let Some(line) = app.response_viewer.filter_line() {
        line.handle_event(&Event::Key(key));
    }
    vec![]
}

/// Reports how the filter line closed, or why it stayed open.
fn filter_closed(app: &mut App, change: Result<FilterChange, FilterError>) -> Vec<Effect> {
    if let Some(message) = filter_status(change) {
        set_status(app, message);
    }
    vec![]
}

/// The status line after the filter line closes or fails: a query that does not parse says
/// why and keeps the line open. Closing it with the filter as it was says nothing.
fn filter_status(change: Result<FilterChange, FilterError>) -> Option<String> {
    match change {
        Ok(FilterChange::Applied(query)) => Some(format!("🔎 Filter on: {query}")),
        Ok(FilterChange::Cleared) => Some("Filter cleared".to_string()),
        Ok(FilterChange::Kept) => None,
        Err(e) => Some(format!("❗ {e}")),
    }
}

/// `t` in the response pane, with the outcome in the status line.
fn switch_response_view(app: &mut App) {
    let Some(response) = &app.active_response else {
        set_status(app, "❗ No response to show as a tree.");
        return;
    };
    let message = match app.response_viewer.toggle_view(&response.body) {
        ViewSwitch::ToTree => "🌳 Tree view: j/k move, Enter folds, t for raw text",
        ViewSwitch::ToRaw => "📄 Raw text view",
        ViewSwitch::NotJson => "❗ Not JSON: the response stays as raw text.",
    };
    set_status(app, message);
}

// -----------------------------------------
// Pasting
// -----------------------------------------

/// Where pasted text goes: a text box takes it as it is, line breaks and all; a one-line
/// field takes it as one line.
#[derive(Debug, Clone, Copy, PartialEq)]
enum PasteInto {
    Lines(TextBox),
    Line(TextLine),
}

/// The text boxes that take several lines.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TextBox {
    CookieJar,
    Import,
    Variables,
    Params,
    Headers,
    Body,
}

/// The one-line fields.
#[derive(Debug, Clone, Copy, PartialEq)]
enum TextLine {
    /// The auth popup's field with the cursor.
    AuthField,
    NewEnvironment,
    Rename,
    Filter,
    /// The line a message to an open WebSocket is typed on.
    Message,
    Url,
    TreeSearch,
    SavePath,
    Passphrase,
    /// The address a sign-in ended on, pasted by the user.
    SignInAddress,
}

/// Pastes `text` where typing would go, as one edit: an open popup's field, else the
/// focused pane's. In the editors it goes in as text in any Vim mode, so pasted letters never
/// run as Vim commands. Panes that take no text, such as the sidebar, ignore it, so pasted
/// text never runs as their key commands either.
fn paste(app: &mut App, text: &str) -> Vec<Effect> {
    let text = unix_line_breaks(text);
    match paste_target(app) {
        Some(PasteInto::Lines(text_box)) => {
            text_area(app, text_box).insert_str(&text);
        }
        Some(PasteInto::Line(line)) => {
            if let Some(field) = text_line(app, line) {
                type_line(field, &one_line(&text));
            }
        }
        None => set_status(app, "❗ Nothing here takes pasted text."),
    }
    vec![]
}

/// Where a paste goes now: the open popup's field (`None` for a popup without one), else
/// the focused pane's.
fn paste_target(app: &App) -> Option<PasteInto> {
    if let Some((.., into)) = POPUPS.iter().find(|(is_open, ..)| is_open(app)) {
        return *into;
    }
    match app.focus {
        Focus::UrlBar => Some(PasteInto::Line(TextLine::Url)),
        Focus::ParamsEditor => Some(PasteInto::Lines(TextBox::Params)),
        Focus::HeadersEditor => Some(PasteInto::Lines(TextBox::Headers)),
        Focus::BodyEditor => Some(PasteInto::Lines(TextBox::Body)),
        Focus::Sidebar | Focus::Response => None,
    }
}

/// The text box that `text_box` names.
fn text_area<'t, 'a>(
    app: &'t mut App<'a>,
    text_box: TextBox,
) -> &'t mut tui_textarea::TextArea<'a> {
    match text_box {
        TextBox::CookieJar => &mut app.cookie_input,
        TextBox::Import => &mut app.import_input,
        TextBox::Variables => &mut app.env_var_input,
        TextBox::Params => &mut app.params_input,
        TextBox::Headers => &mut app.headers_input,
        TextBox::Body => &mut app.body_input,
    }
}

/// The one-line field; `None` for one whose popup or line has closed.
fn text_line<'t>(app: &'t mut App<'_>, line: TextLine) -> Option<&'t mut tui_input::Input> {
    match line {
        TextLine::NewEnvironment => Some(&mut app.new_env_input),
        TextLine::Rename => Some(&mut app.rename_input),
        TextLine::Url => Some(&mut app.url_input),
        line => passing_line(app, line),
    }
}

/// The one-line field of a popup or line that is open only for a while, if it is open.
fn passing_line<'t>(app: &'t mut App<'_>, line: TextLine) -> Option<&'t mut tui_input::Input> {
    match line {
        TextLine::AuthField => app.auth_form.as_mut()?.field_mut(),
        TextLine::Filter => app.response_viewer.filter_line(),
        TextLine::Message => app.message_line.as_mut(),
        TextLine::TreeSearch => app.tree_search.as_mut().map(|search| &mut search.query),
        _ => popup_line(app, line),
    }
}

/// The field of the save, passphrase or sign-in popup that `line` names, if that popup is
/// open and has one.
fn popup_line<'t>(app: &'t mut App<'_>, line: TextLine) -> Option<&'t mut tui_input::Input> {
    match line {
        TextLine::SavePath => app.save_form.as_mut().map(|form| &mut form.path),
        TextLine::Passphrase => app.unlock.as_mut().map(|unlock| &mut unlock.passphrase),
        TextLine::SignInAddress => (app.sign_in.as_mut())
            .filter(|open| matches!(open.ask.prompt, Prompt::Page { .. }))
            .map(|open| &mut open.pasted),
        _ => None,
    }
}

/// Types `text` into `field` at its cursor.
fn type_line(field: &mut tui_input::Input, text: &str) {
    for c in text.chars() {
        field.handle(tui_input::InputRequest::InsertChar(c));
    }
}

/// `text` with every line break as `\n`: terminals send a pasted newline as `\r` or `\r\n`.
fn unix_line_breaks(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// `text` as one line for a one-line field: line breaks at either end dropped (a copied URL
/// often ends with one), and those inside turned into spaces.
fn one_line(text: &str) -> String {
    text.trim_matches('\n').replace('\n', " ")
}

fn set_status(app: &mut App, message: impl Into<String>) {
    app.status_message = Some(message.into());
}

fn selected_node(app: &App) -> Option<VisibleNode> {
    app.get_visible_nodes()
        .into_iter()
        .nth(app.selected_node_idx)
}

/// The selected request as stored in the tree; `None` when nothing or a folder is selected.
fn selected_request(app: &App) -> Option<ApiRequest> {
    match selected_node(app)?.node_type {
        NodeType::Request(req) => Some(*req),
        NodeType::Folder { .. } => None,
    }
}

/// `req` with its URL, headers and body text taken from the editors, or why the headers
/// editor can't be read.
fn with_editor_text(app: &App, mut req: ApiRequest) -> Result<ApiRequest, String> {
    req.url = app.url_input.value().to_string();
    req.headers = parse_headers_from_ui(app.headers_input.lines())?;
    req.body.content = Some(app.body_input.lines().join("\n"));
    Ok(req)
}

/// [`with_editor_text`], or `None` with the reason in the status line after `failed` and `: `.
fn editor_request(app: &mut App, req: ApiRequest, failed: &str) -> Option<ApiRequest> {
    with_editor_text(app, req)
        .map_err(|e| set_status(app, format!("{failed}: {e}")))
        .ok()
}

fn leave_editor(app: &mut App) {
    app.zoom_editor_open = false;
    app.focus = Focus::Sidebar;
}

// --- Popups ---

/// Replaces the cookie jar with the cookie popup's text.
///
/// The popup closes once the text is read; on a bad line it stays open with the text kept.
fn save_cookies(app: &mut App) -> Vec<Effect> {
    let lines = app.cookie_input.lines().iter().map(String::as_str);
    match CookieJar::from_lines(lines, app.clock) {
        Ok(jar) => {
            app.cookie_jar = jar;
            app.cookie_popup_open = false;
            vec![Effect::report(
                Io::SaveCookies,
                "🍪 Cookie Jar saved!",
                "❌ Save failed",
            )]
        }
        // The popup stays open on the user's text, so nothing they typed is lost.
        Err(e) => {
            set_status(app, format!("❌ Cookie Jar not saved: {e}"));
            vec![]
        }
    }
}

/// Imports the curl command in the import popup as a new request.
///
/// The popup closes whether or not the command could be read.
fn import_curl(app: &mut App) -> Vec<Effect> {
    app.import_popup_open = false;
    match importer::parse_curl(&app.import_input.lines().join("\n")) {
        Ok(request) => {
            app.add_new_request(request);
            app.sync_ui_to_selected_node();
            vec![Effect::report(
                Io::SaveCollection,
                "🚀 Successfully imported cURL command!",
                "❌ Save failed",
            )]
        }
        Err(e) => {
            set_status(app, format!("❌ Import Failed: {}", errors::chain(&e)));
            vec![]
        }
    }
}

/// Saves the environment named in the popup. The name is its key in the env files, so it
/// must be new, and can't start with `$`, which JetBrains keeps for `$shared`.
fn add_new_environment(app: &mut App) -> Vec<Effect> {
    let name = app.new_env_input.value().trim().to_string();
    if let Some(problem) = environment_name_problem(app, &name) {
        set_status(app, format!("❗ {problem}"));
        return vec![];
    }
    app.new_env_popup_open = false;
    let env = Environment {
        client_certificate: None,
        structured: Default::default(),
        auth: Default::default(),
        accept_invalid_certs: false,
        id: name.clone(),
        name,
        variables: vec![],
    };
    // Only added to the list once it is saved; see `Then::AddEnvironment`.
    vec![Effect::new(
        Io::SaveEnvironment(env.clone()),
        Then::AddEnvironment(env),
    )]
}

fn environment_name_problem(app: &App, name: &str) -> Option<&'static str> {
    if name.is_empty() {
        return Some("An environment needs a name.");
    }
    if name.starts_with('$') {
        return Some("Environment names can't start with '$'.");
    }
    app.environments
        .iter()
        .any(|env| env.name == name)
        .then_some("An environment with that name exists already.")
}

/// Saves the variables in the popup to the environment selected in the list.
fn save_variables(app: &mut App) -> Vec<Effect> {
    // Row 0 of the environment list is "No Environment", so row n is environment n - 1.
    let env_idx = app.env_popup_selected_idx.saturating_sub(1);
    let variables = match parse_env_vars_from_ui(app.env_var_input.lines()) {
        Ok(variables) => variables,
        // The editor stays open, so the line can be fixed.
        Err(e) => {
            set_status(app, format!("❌ Not saved: {e}"));
            return vec![];
        }
    };
    app.environments[env_idx].variables = variables;
    app.env_var_popup_open = false;
    let env = app.environments[env_idx].clone();
    let ok = format!("✅ Variables saved for {}", env.name);
    vec![Effect::report(
        Io::SaveEnvironment(env),
        ok,
        "❌ Failed to save variables",
    )]
}

/// Turns TLS certificate checks off, or back on, for the environment selected in the list,
/// and saves it. "No Environment" has no setting: requests without one are always checked.
fn toggle_cert_checks(app: &mut App) -> Vec<Effect> {
    let Some(env_idx) = app.env_popup_selected_idx.checked_sub(1) else {
        set_status(app, "❗ 'No Environment' always checks certificates.");
        return vec![];
    };
    let env = &mut app.environments[env_idx];
    env.accept_invalid_certs = !env.accept_invalid_certs;
    let ok = match env.accept_invalid_certs {
        true => format!("🔓 Certificate checks off for {}", env.name),
        false => format!("🔒 Certificate checks on for {}", env.name),
    };
    vec![Effect::report(
        Io::SaveEnvironment(env.clone()),
        ok,
        "❌ Failed to save environment",
    )]
}

fn open_new_env_popup(app: &mut App) {
    app.env_popup_open = false;
    app.new_env_popup_open = true;
    app.new_env_input = tui_input::Input::default();
}

fn open_env_var_popup(app: &mut App) {
    let Some(env_idx) = app.env_popup_selected_idx.checked_sub(1) else {
        set_status(app, "❗ Cannot edit variables for 'No Environment'.");
        return;
    };
    let lines = variables_text(&app.environments[env_idx]);
    app.env_var_input = tui_textarea::TextArea::new(lines);
    app.env_var_popup_open = true;
}

fn choose_environment(app: &mut App) {
    app.env_popup_open = false;
    app.active_env_idx = app.env_popup_selected_idx.checked_sub(1);
    let message = match app.active_env_idx {
        None => "🌍 Environment cleared.".to_string(),
        Some(idx) => format!("🌍 Switched to environment: {}", app.environments[idx].name),
    };
    set_status(app, message);
}

fn rename_selected(app: &mut App) -> Vec<Effect> {
    let Some(node) = selected_node(app) else {
        return vec![];
    };
    let new_name = app.rename_input.value().to_string();
    app.rename_node(&node.id, &new_name);
    vec![Effect::report(
        Io::SaveCollection,
        "✅ Node renamed successfully.",
        "❌ Save failed",
    )]
}

// --- Global shortcuts ---

fn copy_response(app: &mut App) -> Vec<Effect> {
    let Some(response) = &app.active_response else {
        set_status(app, "No response to copy.");
        return vec![];
    };
    vec![Effect::report(
        Io::CopyToClipboard(pretty_body(response)),
        "Response body copied to clipboard!",
        "Copy failed",
    )]
}

/// Opens the save popup on the shown response's body, offering a name from its URL and type.
fn open_save_response(app: &mut App) -> Vec<Effect> {
    let Some(response) = &app.active_response else {
        set_status(app, "No response to save.");
        return vec![];
    };
    let name = save_name::suggest(&response.url, response.content_type());
    app.save_form = Some(SaveForm::new(response.bytes(), name));
    vec![]
}

/// Writes the body to the typed path, replacing a file there only once the user said yes.
fn write_response(app: &mut App) -> Vec<Effect> {
    let Some(form) = &app.save_form else {
        return vec![];
    };
    if form.path().is_empty() {
        set_status(app, "❗ Type the path to save the response to.");
        return vec![];
    }
    vec![Effect::new(
        Io::WriteFile {
            path: form.path().to_string(),
            bytes: form.bytes.clone(),
            replace: form.replaces(),
        },
        Then::SavedResponse,
    )]
}

/// Moves the save popup on by `event`, closing it when the table says so.
fn move_save(app: &mut App, event: SaveEvent) -> Vec<Effect> {
    let Some(form) = app.save_form.as_mut() else {
        return vec![];
    };
    match save_response::step(form.stage, event) {
        Ok(Some(stage)) => form.stage = stage,
        Ok(None) => app.save_form = None,
        Err(e) => set_status(app, format!("❗ {e}")),
    }
    vec![]
}

/// Records how writing the response went: saved, a file in the way, or why it failed.
fn saved_response(app: &mut App, result: Result<Output, String>) {
    let Some(form) = &app.save_form else {
        return;
    };
    let (path, size) = (form.path().to_string(), form.bytes.len());
    let event = match result {
        Ok(Output::Exists) => SaveEvent::Exists,
        Ok(_) => {
            set_status(app, format!("💾 Saved {size} bytes to {path}"));
            SaveEvent::Written
        }
        Err(e) => {
            set_status(app, format!("❌ Not saved to {path}: {e}"));
            SaveEvent::Failed
        }
    };
    move_save(app, event);
}

/// Says where request `id`'s `>>` line saved its response, or why it couldn't: in the
/// status line, and with its handlers' results in the response pane, where a handler's
/// summary arriving later can't hide it.
fn saved_by_request(app: &mut App, id: &str, result: Result<Output, String>) {
    let (mark, line) = match result {
        Ok(Output::Text(path)) => ("💾", format!("Response saved to {path}")),
        Ok(other) => ("❌", format!("Response not saved: unexpected {other:?}")),
        Err(why) => ("❌", format!("Response not saved: {why}")),
    };
    let shown = app.handler_results.remove(id);
    let mut shown = handler::after_logs(vec![], shown).unwrap_or(HandlerOutcome {
        changes: vec![],
        tests: vec![],
        logs: vec![],
        error: None,
    });
    // The pane marks each of these lines itself.
    set_status(app, format!("{mark} {line}"));
    shown.logs.push(line);
    app.handler_results.insert(id.to_string(), shown);
}

/// The response body, pretty-printed when it is JSON and as received otherwise.
fn pretty_body(response: &ApiResponse) -> String {
    serde_json::from_str::<serde_json::Value>(&response.body)
        .ok()
        .and_then(|value| serde_json::to_string_pretty(&value).ok())
        .unwrap_or_else(|| response.body.clone())
}

/// Tab order of the panes.
fn next_focus(focus: &Focus) -> Focus {
    match focus {
        Focus::Sidebar => Focus::UrlBar,
        Focus::UrlBar => Focus::ParamsEditor,
        Focus::ParamsEditor => Focus::HeadersEditor,
        Focus::HeadersEditor => Focus::BodyEditor,
        Focus::BodyEditor => Focus::Response,
        Focus::Response => Focus::Sidebar,
    }
}

/// Turns the mouse off, so the terminal selects text as usual, or back on.
fn toggle_mouse(app: &mut App) -> Vec<Effect> {
    app.mouse = !app.mouse;
    app.last_click = None;
    let ok = match app.mouse {
        true => "Mouse on",
        false => "Mouse off: drag to select text as usual",
    };
    // The shell's error names the direction, so one prefix serves both.
    vec![Effect::report(Io::CaptureMouse(app.mouse), ok, "❌ Mouse")]
}

fn cycle_focus(app: &mut App) -> Vec<Effect> {
    app.zoom_editor_open = false;
    app.focus = next_focus(&app.focus);
    vec![]
}

fn open_env_popup(app: &mut App) -> Vec<Effect> {
    app.env_popup_open = true;
    // Start on the active environment's row (row 0 is "No Environment").
    app.env_popup_selected_idx = app.active_env_idx.map_or(0, |idx| idx + 1);
    vec![]
}

fn save_selected(app: &mut App) -> Vec<Effect> {
    let Some(req) = selected_request(app) else {
        return vec![]; // Folders have nothing to save
    };
    let Some(req) = editor_request(app, req, "❌ Not saved") else {
        return vec![];
    };
    app.update_request_in_tree(&req);
    vec![Effect::report(
        Io::SaveCollection,
        "💾 Collection saved!",
        "❌ Failed to save",
    )]
}

fn new_request(app: &mut App) -> Vec<Effect> {
    let id = Uuid::new_v4().to_string();
    app.add_new_request(ApiRequest {
        in_place: Default::default(),
        imports: vec![],
        id: id.clone(),
        name: "New Request".to_string(),
        url: "http://".to_string(),
        method: HttpMethod::GET,
        headers: HashMap::new(),
        response_handlers: vec![],
        pre_request: vec![],
        body: RequestBody {
            body_type: BodyType::None,
            content: None,
        },
        save_to: None,
        directives: Default::default(),
    });
    vec![Effect::new(
        Io::SaveCollection,
        Then::SelectCreated {
            id,
            ok: "✨ New request created!",
            failed: "❌ Save failed",
        },
    )]
}

fn new_folder(app: &mut App) -> Vec<Effect> {
    let id = Uuid::new_v4().to_string();
    app.add_new_folder(Folder {
        id: id.clone(),
        name: "New Folder".to_string(),
        items: vec![],
    });
    vec![Effect::new(
        Io::SaveCollection,
        Then::SelectCreated {
            id,
            ok: "📁 New folder created!",
            failed: "❌ Save failed",
        },
    )]
}

/// The order `Ctrl+Y` steps through: every method, most used first.
const METHOD_CYCLE: [HttpMethod; 9] = [
    HttpMethod::GET,
    HttpMethod::POST,
    HttpMethod::PUT,
    HttpMethod::DELETE,
    HttpMethod::PATCH,
    HttpMethod::OPTIONS,
    HttpMethod::HEAD,
    HttpMethod::GRAPHQL,
    HttpMethod::WEBSOCKET,
];

/// The method after `method` in [`METHOD_CYCLE`], wrapping from the last to the first.
fn next_method(method: &HttpMethod) -> HttpMethod {
    // Every method is in the cycle (a test checks it), so the position is always found.
    let at = METHOD_CYCLE.iter().position(|m| m == method).unwrap_or(0);
    METHOD_CYCLE[(at + 1) % METHOD_CYCLE.len()].clone()
}

/// The body type a request gets when its method changes: methods with a body keep theirs
/// (starting as JSON if they had none), and methods without one lose it.
fn body_type_for(method: &HttpMethod, current: BodyType) -> BodyType {
    match (method, current) {
        (HttpMethod::POST | HttpMethod::PUT | HttpMethod::PATCH, BodyType::None) => {
            BodyType::RawJson
        }
        (HttpMethod::POST | HttpMethod::PUT | HttpMethod::PATCH, kept) => kept,
        // The body is the query: text, which the engine sends as JSON.
        (HttpMethod::GRAPHQL, BodyType::None) => BodyType::RawText,
        (HttpMethod::GRAPHQL, kept) => kept,
        // The body is the messages to send, as text.
        (HttpMethod::WEBSOCKET, BodyType::None) => BodyType::RawText,
        (HttpMethod::WEBSOCKET, kept) => kept,
        _ => BodyType::None,
    }
}

/// Ctrl+B order of body types.
fn next_body_type(body_type: &BodyType) -> BodyType {
    match body_type {
        BodyType::None => BodyType::RawJson,
        BodyType::RawJson => BodyType::RawText,
        BodyType::RawText => BodyType::FormData,
        BodyType::FormData => BodyType::None,
    }
}

/// The status line when a method, body type or auth is asked of a `run` block.
const ONLY_RUNS: &str =
    "❗ A run block sends other files' requests: it has no method, body type or auth.";

fn cycle_method(app: &mut App) -> Vec<Effect> {
    edit_selected(
        app,
        |req| {
            req.method = next_method(&req.method);
            req.body.body_type = body_type_for(&req.method, req.body.body_type.clone());
            format!("🔄 Method changed to {:?}", req.method)
        },
        "❗ Cannot change HTTP method of a folder.",
    )
}

fn cycle_body_type(app: &mut App) -> Vec<Effect> {
    edit_selected(
        app,
        |req| {
            req.body.body_type = next_body_type(&req.body.body_type);
            format!("🔄 Body type changed to {:?}", req.body.body_type)
        },
        "❗ Cannot change body type of a folder.",
    )
}

/// Applies `edit` to the selected request (with the editors' text) and saves the collection.
/// `edit` returns the status message. With a folder selected, shows `folder_message` instead.
fn edit_selected(
    app: &mut App,
    edit: fn(&mut ApiRequest) -> String,
    folder_message: &str,
) -> Vec<Effect> {
    let Some(node) = selected_node(app) else {
        return vec![];
    };
    let NodeType::Request(req) = node.node_type else {
        set_status(app, folder_message);
        return vec![];
    };
    let mut req = *req;
    if req.method == HttpMethod::RUN {
        set_status(app, ONLY_RUNS);
        return vec![];
    }
    let message = edit(&mut req);
    let Some(req) = editor_request(app, req, "❌ Not saved") else {
        return vec![];
    };
    app.update_request_in_tree(&req);
    vec![Effect::report(
        Io::SaveCollection,
        message,
        "❌ Save failed",
    )]
}

fn open_rename(app: &mut App) -> Vec<Effect> {
    if let Some(node) = selected_node(app) {
        app.rename_popup_open = true;
        app.rename_input = tui_input::Input::default().with_value(node.name);
    }
    vec![]
}

fn open_import(app: &mut App) -> Vec<Effect> {
    app.import_popup_open = true;
    app.import_input = tui_textarea::TextArea::default();
    vec![]
}

fn open_cookies(app: &mut App) -> Vec<Effect> {
    app.cookie_popup_open = true;
    app.cookie_input = tui_textarea::TextArea::new(app.cookie_jar.to_lines(app.clock));
    vec![]
}

fn toggle_zoom(app: &mut App) -> Vec<Effect> {
    if matches!(
        app.focus,
        Focus::ParamsEditor | Focus::HeadersEditor | Focus::BodyEditor
    ) {
        app.zoom_editor_open = !app.zoom_editor_open;
    } else {
        set_status(
            app,
            "❗ You can only zoom the Params, Headers or Body editors.",
        );
    }
    vec![]
}

fn format_body(app: &mut App) -> Vec<Effect> {
    if app.focus != Focus::BodyEditor {
        set_status(app, "❗ You must be in the Body Editor to format JSON.");
        return vec![];
    }
    let raw = app.body_input.lines().join("\n");
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) else {
        set_status(app, "❌ Invalid JSON! Cannot format.");
        return vec![];
    };
    if let Ok(pretty) = serde_json::to_string_pretty(&value) {
        app.body_input = tui_textarea::TextArea::new(pretty.lines().map(String::from).collect());
        set_status(app, "✨ JSON perfectly formatted!");
    }
    vec![]
}

/// Opens the focused request editor's text in the user's editor, as a file whose extension
/// fits it so the editor can highlight it. Other panes have nothing to open.
fn edit_externally(app: &mut App) -> Vec<Effect> {
    let Some(text_box) = EXTERNAL_EDITORS
        .iter()
        .find(|(focus, _)| *focus == app.focus)
        .map(|(_, text_box)| *text_box)
    else {
        set_status(
            app,
            "❗ F6 edits the Params, Headers or Body editor: focus one first.",
        );
        return vec![];
    };
    let extension = extension(app, text_box);
    let text = text_area(app, text_box).lines().join("\n");
    vec![Effect::new(
        Io::EditText { text, extension },
        Then::ReplaceText(text_box),
    )]
}

/// The panes whose text opens in the user's editor.
const EXTERNAL_EDITORS: &[(Focus, TextBox)] = &[
    (Focus::ParamsEditor, TextBox::Params),
    (Focus::HeadersEditor, TextBox::Headers),
    (Focus::BodyEditor, TextBox::Body),
];

/// The file extension of each body type that has one other than `txt`.
const BODY_EXTENSIONS: &[(BodyType, &str)] = &[(BodyType::RawJson, "json")];

/// The extension for `text_box`'s text: the body's follows its type; the rest is text.
fn extension(app: &App, text_box: TextBox) -> &'static str {
    let body_type = selected_request(app)
        .filter(|_| text_box == TextBox::Body)
        .map(|req| req.body.body_type);
    BODY_EXTENSIONS
        .iter()
        .find(|(kind, _)| body_type.as_ref() == Some(kind))
        .map_or("txt", |(_, extension)| extension)
}

fn toggle_vim(app: &mut App) -> Vec<Effect> {
    app.vim_emulation_active = !app.vim_emulation_active;
    // Every toggle starts in Normal mode with nothing selected; the register is kept.
    app.vim.reset();
    for (_, text_box) in EDITORS {
        text_area(app, *text_box).cancel_selection();
    }
    let status = if app.vim_emulation_active {
        "🟢 Vim Mode Enabled"
    } else {
        "🔴 Vim Mode Disabled"
    };
    set_status(app, status);
    vec![]
}

// --- Panes ---

/// Opens the auth popup on the selected node: a request's auth as its headers editor has
/// it, or the auth all of a folder's requests share.
fn open_auth_form(app: &mut App) {
    let Some(node) = selected_node(app) else {
        return set_status(app, "🔑 Select a request or folder to set its auth.");
    };
    let (target, current) = match node.node_type {
        NodeType::Request(req) if req.method == HttpMethod::RUN => {
            return set_status(app, ONLY_RUNS);
        }
        NodeType::Request(_) => match parse_headers_from_ui(app.headers_input.lines()) {
            Ok(headers) => (
                AuthTarget::Request,
                auth::header_of(&headers).map(str::to_string),
            ),
            Err(e) => return set_status(app, format!("❌ Can't set auth: {e}")),
        },
        NodeType::Folder { .. } => (
            AuthTarget::Folder {
                id: node.id.clone(),
                name: node.name.clone(),
            },
            app.folder_auth(&node.id),
        ),
    };
    let auth = auth::Auth::read(current.as_deref()).unwrap_or_else(|| {
        set_status(
            app,
            "❗ Its Authorization isn't Bearer, Basic or OAuth2; Enter replaces it.",
        );
        auth::Auth::None
    });
    let configs = app
        .active_env_idx
        .map(|i| app.environments[i].auth.keys().cloned().collect())
        .unwrap_or_default();
    app.auth_form = Some(AuthForm {
        target,
        kind: auth.kind(),
        fields: crate::app::fields(auth.kind(), &auth.values()),
        row: 0,
        configs,
    });
}

/// A key that moves in or edits the auth popup: rows, the kind, or the field's text.
fn edit_auth_form(form: &mut AuthForm, key: KeyEvent) {
    match (key.code, form.row) {
        (KeyCode::Up, _) => form.row = form.row.saturating_sub(1),
        (KeyCode::Down, _) => form.row = (form.row + 1).min(form.fields.len()),
        (KeyCode::Left, 0) => form.set_kind(form.kind.stepped(-1)),
        (KeyCode::Right, 0) => form.set_kind(form.kind.stepped(1)),
        _ => type_in_field(form, key),
    }
}

/// A key typed into the auth popup's field with the cursor; on the kind row, nothing.
fn type_in_field(form: &mut AuthForm, key: KeyEvent) {
    if let Some(field) = form.field_mut() {
        field.handle_event(&Event::Key(key));
    }
}

/// Sets the popup's auth on its target: in the headers editor for a request, or in every
/// request of a folder, saved at once.
fn set_auth(app: &mut App) -> Vec<Effect> {
    let Some(form) = app.auth_form.take() else {
        return vec![];
    };
    let value = form.auth().header();
    match form.target {
        AuthTarget::Request => {
            let lines = auth::with_header_line(app.headers_input.lines(), value.as_deref());
            app.headers_input = tui_textarea::TextArea::new(lines);
            set_status(app, "🔑 Auth set in the headers; Ctrl+S saves the request.");
            vec![]
        }
        AuthTarget::Folder { id, name } => {
            let count = app.set_folder_auth(&id, value.as_deref());
            app.sync_ui_to_selected_node();
            vec![Effect::report(
                Io::SaveCollection,
                format!("🔑 Auth set on the {count} request(s) in folder \"{name}\"."),
                "❌ Failed to save auth",
            )]
        }
    }
}

/// Which values a copied curl command carries.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Values {
    /// `{{variables}}` as written, and no cookies from the jar: nothing secret is copied.
    Kept,
    /// Globals, request variables and the environment filled in, and the jar's cookies
    /// added: the command sends what the app would.
    Filled,
}

/// Copies the selected request, as the editors show it, as a curl command.
fn copy_as_curl(app: &mut App, values: Values) -> Vec<Effect> {
    let Some(req) = selected_request(app) else {
        set_status(app, "📋 Select a request to copy it as curl.");
        return vec![];
    };
    let Some(req) = editor_request(app, req, "❌ Not copied") else {
        return vec![];
    };
    let pending = pending(app, req, Purpose::CopyFilled, None);
    match values {
        Values::Kept => {
            let insecure = pending
                .env
                .as_ref()
                .is_some_and(|env| env.accept_invalid_certs);
            let sent = match crate::export::over_http(*pending.request) {
                Ok(sent) => sent,
                Err(why) => {
                    set_status(app, format!("❌ Not copied: {why}"));
                    return vec![];
                }
            };
            let certificate = pending
                .env
                .as_ref()
                .and_then(|env| env.client_certificate.as_ref());
            let io = Io::CopyToClipboard(curl_export::command(&sent, insecure, certificate));
            let copied = "📋 Copied as curl, {{variables}} kept (Y fills them in).";
            vec![Effect::report(io, copied, "Copy failed")]
        }
        Values::Filled => scripts_first(app, pending).into_iter().collect(),
    }
}

/// Reads the selected request's history, to open it in the history popup.
fn open_history(app: &mut App) -> Vec<Effect> {
    let found = selected_request(app)
        .and_then(|req| history::find(&app.root_collection, &req.id).map(|(key, _)| key));
    let Some(key) = found else {
        set_status(app, "📜 History is kept per request: select one.");
        return vec![];
    };
    vec![Effect::new(
        Io::LoadHistory(key.clone()),
        Then::ShowHistory { key },
    )]
}

/// Puts the selected past response in the response pane, in place of the popup.
fn show_past_response(app: &mut App) {
    let Some(list) = app.history_list.take() else {
        return;
    };
    let entry = &list.entries[list.selected];
    app.is_loading = false;
    app.response_viewer.reset_scroll();
    app.active_response = Some(entry.response.clone());
    // The handlers' report was for the latest response, not this one.
    if let Some(id) = &app.active_request_id {
        app.handler_results.remove(id);
    }
    let when = history::utc(entry.received_at);
    set_status(
        app,
        format!("📜 '{}' as answered at {when}.", list.key.name),
    );
}

/// Opens the sidebar's search, remembering the selected row to come back to.
fn open_tree_search(app: &mut App) -> Vec<Effect> {
    app.tree_search = Some(TreeSearch {
        query: tui_input::Input::default(),
        previous: app.selected_node_idx,
    });
    vec![]
}

/// After the query changed: selects the first request found, or, with no words left, the
/// row selected before the search, where the whole tree shows again.
fn select_first_found(app: &mut App) {
    let Some(previous) = app.tree_search.as_ref().map(|search| search.previous) else {
        return;
    };
    let first_request = app
        .get_visible_nodes()
        .iter()
        .position(|node| matches!(node.node_type, NodeType::Request(_)));
    app.selected_node_idx = match app.search_query() {
        Some(_) => first_request.unwrap_or(0),
        None => previous,
    };
    app.sync_ui_to_selected_node();
}

/// Closes the search on the selected row: the whole tree returns with the folders around
/// that row opened, and the row stays selected. With nothing found it is like cancelling.
fn pick_search_result(app: &mut App) -> Vec<Effect> {
    let Some(id) = selected_node(app).map(|node| node.id) else {
        set_status(app, "❗ No request matches; back to the tree as it was.");
        return cancel_tree_search(app);
    };
    app.tree_search = None;
    let folders = crate::tree_search::folders_around(&app.root_collection.items, &id);
    app.expanded_folders.extend(folders.unwrap_or_default());
    select_node(app, &id);
    vec![]
}

/// Closes the search, back to the whole tree and the row selected before it opened.
fn cancel_tree_search(app: &mut App) -> Vec<Effect> {
    if let Some(search) = app.tree_search.take() {
        app.selected_node_idx = search.previous;
        app.sync_ui_to_selected_node();
    }
    vec![]
}

fn select_next(app: &mut App) {
    if app.selected_node_idx + 1 < app.get_visible_nodes().len() {
        app.selected_node_idx += 1;
        app.sync_ui_to_selected_node();
    }
}

fn select_previous(app: &mut App) {
    if app.selected_node_idx > 0 {
        app.selected_node_idx -= 1;
        app.sync_ui_to_selected_node();
    }
}

/// Enter on a folder opens or closes it; on a request, sends it.
fn activate_selected(app: &mut App) -> Vec<Effect> {
    let Some(node) = selected_node(app) else {
        return vec![];
    };
    match node.node_type {
        NodeType::Folder { expanded: true } => {
            app.expanded_folders.remove(&node.id);
            vec![]
        }
        NodeType::Folder { expanded: false } => {
            app.expanded_folders.insert(node.id);
            vec![]
        }
        NodeType::Request(req) => send_request(app, *req).into_iter().collect(),
    }
}

/// Sends the selected request as the editors show it, from whichever pane has the focus.
fn send_selected(app: &mut App) -> Vec<Effect> {
    let Some(req) = selected_request(app) else {
        set_status(app, "❗ Select a request to send it.");
        return vec![];
    };
    send_request(app, req).into_iter().collect()
}

/// Sends `req` as the editors show it, with globals and request variables filled in, its
/// own cookies in one `Cookie` header, and the active environment for other `{{variables}}`.
///
/// The jar is not added here: which of its cookies go depends on the URL after
/// `{{variables}}` are resolved, so the engine adds them from the snapshot the shell sends.
fn send_request(app: &mut App, req: ApiRequest) -> Option<Effect> {
    let req = editor_request(app, req, "❌ Not sent")?;
    match req.method {
        HttpMethod::RUN => send_block(app, &req),
        // Its list is being sent: two at once would mix up whose turn it is.
        _ if app
            .block_run
            .as_ref()
            .is_some_and(|run| run.block == req.id) =>
        {
            still_sending(app);
            None
        }
        _ => scripts_first(app, pending(app, req, Purpose::Send, None)),
    }
}

/// Sends the first of the requests `block`, a `run` block, names; each goes out once the
/// one before it is done. One block is sent at a time, so each knows its own responses.
fn send_block(app: &mut App, block: &ApiRequest) -> Option<Effect> {
    if app.block_run.is_some() {
        still_sending(app);
        return None;
    }
    let files = |path: &str| variables::requests_at(&app.root_collection, path);
    let steps = reuse::steps(block, &files);
    app.block_run = Some(BlockRun::new(block, steps));
    request_started(app, block.id.clone());
    send_next(app)
}

/// Says that the block or list being sent has to finish first.
fn still_sending(app: &mut App) {
    if let Some(run) = &app.block_run {
        let status = format!(
            "❗ '{}' is still being sent: wait for it to finish.",
            run.name
        );
        set_status(app, status);
    }
}

/// Sends the next request of the block being sent that can be, or ends the block when none
/// is left.
fn send_next(app: &mut App) -> Option<Effect> {
    while let Some((request, at)) = app.block_run.as_mut()?.next() {
        let sent = scripts_first(app, pending(app, request, Purpose::Send, Some(at)));
        if sent.is_some() {
            return sent;
        }
        let why = app.status_message.clone().unwrap_or_default();
        app.block_run.as_mut()?.finish(Err(why));
    }
    end_block(app);
    None
}

/// Forgets the block being sent, saying how it went.
fn end_block(app: &mut App) {
    if let Some(run) = app.block_run.take() {
        app.loading_requests.remove(&run.block);
        if app.active_request_id.as_ref() == Some(&run.block) {
            app.is_loading = false;
        }
        set_status(app, run.summary());
    }
}

/// Goes on with the block being sent if request `id`, now done with `result`, is the one
/// it waits for.
fn step_done(app: &mut App, id: &str, result: Result<(), String>) -> Option<Effect> {
    let run = app.block_run.as_mut().filter(|run| run.waits_for(id))?;
    run.finish(result);
    send_next(app)
}

/// Shows request `id`'s response and what its scripts did as those of the block that sent
/// it, if one waits for it.
fn show_in_block(app: &mut App, id: &str) {
    let Some(run) = app.block_run.as_ref().filter(|run| run.waits_for(id)) else {
        return;
    };
    let block = run.block.clone();
    if let Some(outcome) = app.handler_results.get(id).cloned() {
        app.handler_results.insert(block.clone(), outcome);
    } else {
        app.handler_results.remove(&block);
    }
    if let Some(response) = app.responses.get(id).cloned() {
        if app.active_request_id.as_ref() == Some(&block) {
            app.active_response = Some(response.clone());
        }
        app.responses.insert(block, response);
    }
}

/// `req` waiting to go out under the active environment, for `purpose`; `step` is which
/// send of a list it is (from 0) when the block being sent sends it.
fn pending(app: &App, req: ApiRequest, purpose: Purpose, step: Option<usize>) -> Pending {
    Pending {
        at: step.unwrap_or(0),
        in_block: step.is_some(),
        written: Box::new(req.clone()),
        request: Box::new(request_paths::rebase_request(req, crate::WORKSPACE_ROOT)),
        env: app.active_env_idx.map(|idx| app.environments[idx].clone()),
        purpose,
    }
}

/// `pending`'s request handed to the worker to read the `<@` files its body names and run
/// its pre-request scripts first, if it has either; else what [`proceed`] does with it now.
fn scripts_first(app: &mut App, pending: Pending) -> Option<Effect> {
    let body = pending.request.body.content.as_deref();
    if pending.request.pre_request.is_empty() && !body.is_some_and(body_files::has_filled) {
        let (env, none) = (pending.env.as_ref(), Variables::new());
        let names = crate::in_place::names(&app.globals, &pending.request.in_place, &none, env);
        return proceed(app, pending, &names, none);
    }
    let requests = variables::in_reach(&app.root_collection, &pending.request);
    let requests: Vec<&ApiRequest> = requests.iter().collect();
    let response_of = |name: &str| {
        variables::latest_response(name, &pending.request, &requests, &app.responses).cloned()
    };
    let env = pending.env.as_ref();
    let none = Variables::new();
    let names = crate::in_place::names(&app.globals, &pending.request.in_place, &none, env);
    let at = pending.at;
    let substitute = |text: &str| prerequest::substitute(text, &names, at, &response_of, env);
    let seen = prerequest::seen(&pending.request, &substitute, env, at);
    Some(Effect::new(
        Io::RunPreRequest {
            seen: Box::new(seen),
            globals: app.globals.clone(),
            pending,
        },
        Then::Nothing,
    ))
}

/// Keeps what `pending`'s pre-request scripts did to the globals and logged, then does
/// what [`proceed`] does with it; or, when they failed, says it was not sent or copied.
fn pre_request_ran(
    app: &mut App,
    pending: Pending,
    outcome: Result<prerequest::Outcome, String>,
) -> Vec<Effect> {
    let outcome = match outcome.and_then(prerequest::Outcome::checked) {
        Ok(outcome) => outcome,
        Err(why) => {
            set_status(app, format!("{} {why}", refused(pending.purpose)));
            return not_sent(app, &pending, why).into_iter().collect();
        }
    };
    let env = pending.env.as_ref();
    let names = outcome.names(&app.globals, &pending.request.in_place, env);
    handler::apply(&mut app.globals, &outcome.changes);
    let save = save_changed_globals(&outcome.changes);
    if pending.purpose == Purpose::Send && !outcome.logs.is_empty() {
        app.pre_request_logs
            .insert(pending.request.id.clone(), outcome.logs);
    }
    let sent = proceed(app, pending.clone(), &names, outcome.variables).or_else(|| {
        let why = app.status_message.clone().unwrap_or_default();
        not_sent(app, &pending, why)
    });
    save.into_iter().chain(sent).collect()
}

/// Goes on with the block being sent when `pending`, the request it waits for, was not
/// sent. One copied as curl, or sent by itself, meanwhile is no step of the block.
fn not_sent(app: &mut App, pending: &Pending, why: String) -> Option<Effect> {
    match pending.in_block {
        true => step_done(app, &pending.request.id, Err(why)),
        false => None,
    }
}

/// The start of the status line when a request is not sent or copied.
fn refused(purpose: Purpose) -> &'static str {
    match purpose {
        Purpose::Send => "❌ Not sent:",
        Purpose::CopyFilled => "❌ Not copied:",
    }
}

/// Sends or copies `pending`'s request with `names` (the request variables its scripts set,
/// its file's in-place variables, the globals and the environment's lists) and request
/// variables filled in, its own cookies in one `Cookie` header; or says why it can't be.
/// The first send of a list starts the rest. `set` is the request variables alone.
fn proceed(app: &mut App, pending: Pending, names: &Variables, set: Variables) -> Option<Effect> {
    let purpose = pending.purpose;
    let (mut req, sends) = filled_in(app, &pending, names, set)
        .map_err(|e| set_status(app, format!("{} {e}", refused(purpose))))
        .ok()?;
    let env = pending.env;
    req.headers = with_one_cookie_header(req.headers);
    if let (Purpose::Send, Some(save)) = (purpose, &req.save_to) {
        let save = crate::save_to::filled(save, env.as_ref(), &mut crate::dynamic::Live::now())
            .map_err(|e| set_status(app, format!("{} {e}", refused(purpose))))
            .ok()?;
        app.pending_saves.insert(req.id.clone(), save);
    }
    let request = Box::new(req);
    Some(match purpose {
        Purpose::Send => send_effect(app, request, env),
        Purpose::CopyFilled => {
            let insecure = env.as_ref().is_some_and(|env| env.accept_invalid_certs);
            Effect::report(
                Io::CopyFilledCurl {
                    request,
                    env,
                    insecure,
                },
                copied_filled(sends),
                "Copy failed",
            )
        }
    })
}

/// `pending`'s request with `names` and request variables filled in, and how many sends its
/// lists make, if it uses any; or why it can't go out. For a send, what its handlers can
/// read of it is kept, and a list's first send has the rest wait to follow it.
fn filled_in(
    app: &mut App,
    pending: &Pending,
    names: &Variables,
    set: Variables,
) -> Result<(ApiRequest, Option<usize>), String> {
    let request = &pending.request;
    let sends = value_lists::sends(request, names)?;
    let filled = with_variables(app, ApiRequest::clone(request), names, pending.at)?;
    if pending.purpose == Purpose::Send {
        if let (Some(of), 0) = (sends, pending.at) {
            send_the_rest(app, pending, of)?;
        }
        let sent = value_lists::sent(request, sends, names, set, pending.at);
        app.sent.insert(request.id.clone(), sent);
    }
    Ok((filled, sends))
}

/// Has the sends after `pending`, the first of `of` over a list, wait for it: as steps of the
/// block it is in, or of its own.
fn send_the_rest(app: &mut App, pending: &Pending, of: usize) -> Result<(), String> {
    match app.block_run.as_mut() {
        Some(run) if pending.in_block => run.repeat(&pending.written, of),
        Some(run) => {
            return Err(format!(
                "it goes out once per value of a list, and '{}' is still being sent",
                run.name
            ));
        }
        None => app.block_run = Some(BlockRun::over_list(&pending.written, of)),
    }
    Ok(())
}

/// The status line for a request copied with its values, whose lists make `sends` sends.
fn copied_filled(sends: Option<usize>) -> String {
    let which = sends.map_or(String::new(), |of| {
        format!(" for value {}", Turn { at: 0, of })
    });
    format!("📋 Copied as curl{which} with values filled in: it may hold secrets.")
}

/// `req` with `names` and request variables filled into its URL, header values and body,
/// as its send `at` (from 0) takes them from their lists, or why one can't be. Request
/// variables name requests in `req`'s own file, or in one it
/// imports.
fn with_variables(
    app: &App,
    req: ApiRequest,
    names: &Variables,
    at: usize,
) -> Result<ApiRequest, String> {
    let requests = variables::in_reach(&app.root_collection, &req);
    let requests: Vec<&ApiRequest> = requests.iter().collect();
    let asking = req.clone();
    let response_of =
        |name: &str| variables::latest_response(name, &asking, &requests, &app.responses).cloned();
    variables::fill_request(req, names, at, &response_of)
}

/// `headers` with every spelling of the `Cookie` header (`cookie`, `COOKIE`, ...) folded
/// into one `Cookie` header holding the request's own cookies.
///
/// Cookies are sorted by name and the spellings folded into one, so the same inputs always
/// send the same header; separate spellings would otherwise reach the engine's `HashMap`
/// and one would be dropped at random. The engine later adds the jar's cookies for names
/// this header does not set, so the request's own cookie wins a clash.
fn with_one_cookie_header(mut headers: HashMap<String, String>) -> HashMap<String, String> {
    // Name → the cookie as sent ("name=value", or a bare name the request wrote as is).
    let mut cookies: BTreeMap<String, String> = BTreeMap::new();
    let mut spellings: Vec<String> = headers
        .keys()
        .filter(|name| name.eq_ignore_ascii_case("cookie"))
        .cloned()
        .collect();
    spellings.sort(); // a fixed order, in case two spellings name the same cookie
    for spelling in spellings {
        let own = headers.remove(&spelling).unwrap_or_default();
        cookies.extend(cookie_pairs(&own));
    }
    if !cookies.is_empty() {
        let header = cookies.into_values().collect::<Vec<_>>().join("; ");
        headers.insert("Cookie".to_string(), header);
    }
    headers
}

/// The cookies in a `Cookie` header value, keyed by name, each kept as written.
fn cookie_pairs(header: &str) -> impl Iterator<Item = (String, String)> + '_ {
    header
        .split(';')
        .map(str::trim)
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let name = pair.split_once('=').map_or(pair, |(name, _)| name).trim();
            (name.to_string(), pair.to_string())
        })
}

/// `Delete` or `Backspace` in the sidebar: asks before deleting the selected node, since a
/// delete is saved at once and a folder takes everything in it along.
fn ask_to_delete_selected(app: &mut App) {
    if let Some(node) = selected_node(app) {
        let what = describe_node(&node, app.items_inside(&node.id));
        app.pending_delete = Some(PendingDelete { id: node.id, what });
    }
}

/// A node in words, for the delete prompt and the status line.
fn describe_node(node: &VisibleNode, items_inside: usize) -> String {
    let name = &node.name;
    match (&node.node_type, items_inside) {
        (NodeType::Request(_), _) => format!("request \"{name}\""),
        (NodeType::Folder { .. }, 0) => format!("empty folder \"{name}\""),
        (NodeType::Folder { .. }, 1) => format!("folder \"{name}\" and the 1 item in it"),
        (NodeType::Folder { .. }, n) => format!("folder \"{name}\" and the {n} items in it"),
    }
}

/// Deletes the confirmed node and saves; the status line names what went.
fn delete(app: &mut App, pending: PendingDelete) -> Vec<Effect> {
    app.delete_node(&pending.id);
    // Keep the cursor on a row that still exists.
    let last = app.get_visible_nodes().len().saturating_sub(1);
    app.selected_node_idx = app.selected_node_idx.min(last);
    app.sync_ui_to_selected_node();
    vec![Effect::report(
        Io::SaveCollection,
        format!("🚮 Deleted {}.", pending.what),
        "❌ Failed to save after delete",
    )]
}

/// Copies the editors into the selected request in memory, without saving.
fn commit_url(app: &mut App) {
    if let Some(req) = selected_request(app)
        && let Some(req) = editor_request(app, req, "❌ Not updated")
    {
        app.update_request_in_tree(&req);
        set_status(app, "📝 URL updated in memory. (Ctrl+S to save)");
    }
}

/// The editor the focus is on; the body editor for a pane that isn't one.
fn focused_editor<'t, 'a>(app: &'t mut App<'a>) -> &'t mut tui_textarea::TextArea<'a> {
    let text_box = editor_box(app.focus).unwrap_or(TextBox::Body);
    text_area(app, text_box)
}

/// The request editors' text boxes, by the focus that edits each.
const EDITORS: &[(Focus, TextBox)] = &[
    (Focus::ParamsEditor, TextBox::Params),
    (Focus::HeadersEditor, TextBox::Headers),
    (Focus::BodyEditor, TextBox::Body),
];

fn editor_box(focus: Focus) -> Option<TextBox> {
    EDITORS
        .iter()
        .find(|(each, _)| *each == focus)
        .map(|(_, text_box)| *text_box)
}

/// Starts Vim afresh in Normal mode when keys reach another editor, taking down the last
/// editor's selection: Vim's state belongs to one editor.
fn follow_editor(app: &mut App) {
    if app.vim_editor == Some(app.focus) {
        return;
    }
    if let Some(old) = app.vim_editor.and_then(editor_box) {
        text_area(app, old).cancel_selection();
    }
    app.vim.reset();
    app.vim_editor = Some(app.focus);
}

/// Routes a key pressed in the params, headers or body editor: Esc leaves for the sidebar
/// (from vim's Normal mode only, when vim is on); every other key edits the focused editor.
fn editor_key(app: &mut App, key: KeyEvent) -> Vec<Effect> {
    let outcome = if app.vim_emulation_active {
        follow_editor(app);
        let mut vim = std::mem::take(&mut app.vim);
        let outcome = vim::handle(focused_editor(app), &mut vim, key);
        app.vim = vim;
        outcome
    } else {
        vim::Outcome {
            typed: key.code != KeyCode::Esc,
            leave: key.code == KeyCode::Esc,
            ..vim::Outcome::default()
        }
    };
    let (vim_on, mode) = (app.vim_emulation_active, app.vim.mode());
    let editor = focused_editor(app);
    apply_vim_style(editor, vim_on, mode);
    if outcome.typed {
        editor.input(key);
    }
    if outcome.leave {
        leave_editor(app);
    }
    if let Some(error) = outcome.error {
        set_status(app, format!("❗ {error}"));
    }
    outcome.yanked.map_or_else(Vec::new, |text| {
        vec![Effect::new(
            Io::CopyToClipboard(text),
            Then::WarnClipboardOnce,
        )]
    })
}

// -----------------------------------------
// Worker messages
// -----------------------------------------

/// Applies a message from the network worker.
pub fn on_ui_message(app: &mut App, message: UiMessage) -> Vec<Effect> {
    match message {
        UiMessage::RequestStarted(id) => {
            request_started(app, id);
            vec![]
        }
        UiMessage::RequestCompleted(id, result) => request_completed(app, id, result),
        UiMessage::HandlersRan(id, outcome) => handlers_ran(app, id, outcome),
        UiMessage::PreRequestRan(pending, outcome) => pre_request_ran(app, pending, outcome),
        UiMessage::Agent(event) => agent_event(app, event),
        UiMessage::SignIn(news) => {
            sign_in_news(app, news);
            vec![]
        }
        UiMessage::Live { id, serial, news } => live_news(app, id, serial, news),
    }
}

/// Applies `news` of request `id`'s send `serial`.
fn live_news(app: &mut App, id: String, serial: u64, news: LiveNews) -> Vec<Effect> {
    match news {
        LiveNews::Socket(happened) => socket_news(app, id, serial, happened),
        LiveNews::Stream(streamed) => {
            stream_news(app, id, serial, streamed);
            vec![]
        }
    }
}

/// Adds what was `streamed` to request `id`'s response so far, if it is still its latest
/// send.
fn stream_news(app: &mut App, id: String, serial: u64, streamed: crate::engine::Streamed) {
    let reading = crate::live_stream::heard(app.streams.remove(&id), serial, streamed);
    app.streams.extend(reading.map(|reading| (id, reading)));
}

// --- WebSockets ---

/// Starts request `request`'s socket as the app's next send, ending an earlier one of the
/// same request, and clears the pane for it as a send does.
fn open_socket(app: &mut App, request: Box<ApiRequest>, env: Option<Environment>) -> Io {
    app.socket_serial += 1;
    let serial = app.socket_serial;
    app.sockets.insert(request.id.clone(), Session::new(serial));
    app.handler_results.remove(&request.id);
    if app.active_request_id.as_ref() == Some(&request.id) {
        app.response_viewer.reset_scroll();
        app.active_response = None;
    }
    Io::OpenSocket {
        serial,
        request,
        env,
    }
}

/// Applies what `happened` on request `id`'s socket, if it is still its latest send. Once
/// the socket ends it is done with as a response is: closed, it is kept and its handlers
/// run; failed, the status line says why.
fn socket_news(app: &mut App, id: String, serial: u64, happened: Happened) -> Vec<Effect> {
    let Some(session) = app.sockets.get(&id).filter(|s| s.serial == serial) else {
        return vec![];
    };
    let session = session.clone().after(happened);
    app.sockets.insert(id.clone(), session.clone());
    let Phase::Ended(ending) = &session.phase else {
        return vec![];
    };
    if app.active_request_id.as_ref() == Some(&id) {
        app.message_line = None;
    }
    let effects = request_completed(app, id.clone(), socket_result(&session, ending));
    if matches!(ending, Ending::ByYou | Ending::ByServer { .. }) {
        let closed = format!("🔌 WebSocket {ending}.");
        set_status(app, about_request(app, &id, closed));
    }
    effects
}

/// What a socket that ended came to: its conversation, or why it failed, said once
/// (the status line already puts "Request failed:" before it).
fn socket_result(session: &Session, ending: &Ending) -> Result<ApiResponse, String> {
    match (session.response(), ending) {
        (Some(response), _) => Ok(response),
        (None, Ending::Failed(why)) => Err(why.clone()),
        (None, _) => Err(ending.to_string()),
    }
}

/// News about a request, named when another request is selected, so it can be told apart.
fn about_request(app: &App, id: &str, news: String) -> String {
    let other = app.active_request_id.as_deref() != Some(id);
    match history::find(&app.root_collection, id) {
        Some((_, request)) if other => format!("'{}': {news}", request.name),
        _ => news,
    }
}

/// The selected request's socket, while it is open or opening.
fn live_socket<'a>(app: &'a App) -> Option<(&'a String, &'a Session)> {
    let id = app.active_request_id.as_ref()?;
    Some(id).zip(app.sockets.get(id).filter(|s| s.is_live()))
}

/// What the status line says when a key wants an open WebSocket and there is none.
const NO_SOCKET: &str = "❗ No open WebSocket here: send a WEBSOCKET request (F5) to open one.";

/// Opens the line to type a message to the selected request's socket, if it is open.
fn open_message_line(app: &mut App) -> Vec<Effect> {
    match live_socket(app).is_some_and(|(_, session)| session.is_open()) {
        true => app.message_line = Some(Input::default()),
        false => set_status(app, NO_SOCKET),
    }
    vec![]
}

/// Stops the selected request's stream while it is read, else asks its socket to close.
fn close_socket(app: &mut App) -> Vec<Effect> {
    let id = app.active_request_id.clone();
    match id.and_then(|id| Some(id.clone()).zip(app.streams.get(&id))) {
        Some((id, reading)) => {
            let io = Io::StopStream {
                id,
                serial: reading.serial,
            };
            vec![Effect::new(io, Then::Nothing)]
        }
        None => socket_command(app, Command::Close),
    }
}

/// Sends the typed message on the selected request's socket, clearing the line for the
/// next; an empty line sends nothing.
fn send_message(app: &mut App) -> Vec<Effect> {
    let Some(line) = app.message_line.as_mut() else {
        return vec![];
    };
    let text = line.value().to_string();
    if text.is_empty() {
        return vec![];
    }
    *line = Input::default();
    socket_command(app, Command::Send(text))
}

/// Hands `command` to the selected request's socket, or says there is none.
fn socket_command(app: &mut App, command: Command) -> Vec<Effect> {
    let Some((id, session)) = live_socket(app) else {
        app.message_line = None;
        set_status(app, NO_SOCKET);
        return vec![];
    };
    let io = Io::SocketCommand {
        id: id.clone(),
        serial: session.serial,
        command,
    };
    vec![Effect::new(io, Then::Nothing)]
}

/// A key typed on the message line, which takes every key while it is open; `Enter` and
/// `Esc` are the keymap's.
fn message_line_key(app: &mut App, key: KeyEvent) -> Vec<Effect> {
    if let Some(line) = app.message_line.as_mut() {
        line.handle_event(&Event::Key(key));
    }
    vec![]
}

// --- Agents ---

/// Applies `event`, something an agent did through the window ([`crate::remote`]).
///
/// The rule: the window moves to the request an agent shows or sends, unless the user is
/// busy there, with a popup, a search or a zoomed editor open or with edits to the selected
/// request not yet put in it; asked only to show, the agent is told why not. A request sent
/// for an agent is shown as if sent from the window, if the window has it under that name.
fn agent_event(app: &mut App, event: remote::Event) -> Vec<Effect> {
    use remote::Event;
    match event {
        Event::Note(note) => {
            if let Some(said) = remote::note(&mut app.agents, note) {
                set_status(app, said);
            }
            vec![]
        }
        Event::Show(at, pane, reply) => {
            reply.answer(show_for_agent(app, &at, pane));
            vec![]
        }
        Event::Started(at) => {
            started_for_agent(app, &at);
            vec![]
        }
        Event::Completed(at, result) => match window_request(app, &at) {
            Some(id) => request_completed(app, id, result),
            None => vec![],
        },
    }
}

/// Marks the request at `at` as sending, if the window has it, moving there if the user is
/// not busy.
fn started_for_agent(app: &mut App, at: &remote::Located) {
    if let Some(id) = window_request(app, at) {
        // Busy, the window stays; the response waits under its request.
        show_for_agent(app, at, Pane::Request).ok();
        request_started(app, id);
    }
}

/// The window's id of the request at `at`, if the window has a request there by that name:
/// a file changed since the window read it may hold another request at that place.
fn window_request(app: &App, at: &remote::Located) -> Option<String> {
    let id = at.id();
    let (_, request) = history::find(&app.root_collection, &id)?;
    (request.name == at.name).then_some(id)
}

/// Moves the window to the request at `at` and shows it in `pane`, or says why not.
fn show_for_agent(app: &mut App, at: &remote::Located, pane: Pane) -> Result<(), String> {
    let id = window_request(app, at).ok_or_else(|| {
        format!(
            "the window has no request {:?} in {}; restart it to read the file again",
            at.name, at.file
        )
    })?;
    if let Some(busy) = busy(app) {
        return Err(format!("the window is busy: {busy}"));
    }
    let folders = remote::folders_to(&app.root_collection.items, &id).unwrap_or_default();
    app.expanded_folders.extend(folders);
    select_node(app, &id);
    app.focus = match pane {
        Pane::Sidebar => Focus::Sidebar,
        Pane::Request => Focus::UrlBar,
        Pane::Response => Focus::Response,
    };
    Ok(())
}

/// What the user is doing that moving the window would get in the way of, if anything.
fn busy(app: &App) -> Option<&'static str> {
    if POPUPS.iter().any(|(is_open, ..)| is_open(app)) {
        Some("a popup or search is open")
    } else if app.zoom_editor_open {
        Some("an editor is zoomed")
    } else if unsaved_edits(app) {
        Some("the selected request has edits not yet put in it")
    } else {
        None
    }
}

/// Whether the editors hold text the selected request does not, which moving away would
/// drop.
fn unsaved_edits(app: &App) -> bool {
    let Some(request) = selected_request(app) else {
        return false;
    };
    let kept = |r: &ApiRequest| {
        (
            r.url.clone(),
            r.headers.clone(),
            r.body.content.clone().unwrap_or_default(),
        )
    };
    let editors = with_editor_text(app, request.clone()).map(|r| kept(&r));
    editors != Ok(kept(&request))
}

/// Applies `outcome`, what request `id`'s response handlers did, to the app: their changes
/// go to the globals, the outcome is kept for the response pane, and its summary goes to
/// the status line, naming the request unless it is selected.
fn handlers_ran(app: &mut App, id: String, outcome: HandlerOutcome) -> Vec<Effect> {
    handler::apply(&mut app.globals, &outcome.changes);
    let save = save_changed_globals(&outcome.changes);
    // What the pre-request scripts logged, kept when the response came, goes first.
    let before = app.handler_results.remove(&id).map(|o| o.logs);
    let outcome = handler::after_logs(before.unwrap_or_default(), Some(outcome))
        .expect("an outcome stays an outcome");
    if let Some(summary) = handler::summary(&outcome) {
        let name = history::find(&app.root_collection, &id).map(|(_, req)| req.name.clone());
        match name {
            Some(name) if app.active_request_id.as_ref() != Some(&id) => {
                set_status(app, format!("'{name}': {summary}"));
            }
            _ => set_status(app, summary),
        }
    }
    let passed = handler::passed(&outcome);
    app.handler_results.insert(id.clone(), outcome);
    show_in_block(app, &id);
    let next = step_done(app, &id, passed);
    save.into_iter().chain(next).collect()
}

fn request_started(app: &mut App, id: String) {
    if app.active_request_id.as_ref() == Some(&id) {
        app.is_loading = true;
        app.response_viewer.reset_scroll();
        app.active_response = None;
    }
    app.handler_results.remove(&id);
    app.loading_requests.insert(id);
}

/// Stores a finished request's response (storing its cookies in the jar) and, if it is
/// the selected request, shows it.
fn request_completed(
    app: &mut App,
    id: String,
    result: Result<ApiResponse, String>,
) -> Vec<Effect> {
    app.loading_requests.remove(&id);
    // A stream read to its end is the response now, shown as any other.
    app.streams.remove(&id);
    show_pre_request_logs(app, &id);
    let save = app.pending_saves.remove(&id);
    let answered = result
        .as_ref()
        .ok()
        .map(|response| answered(app, &id, response, save));
    let failure = result.as_ref().err().cloned();
    if app.active_request_id.as_ref() == Some(&id) {
        show_result(app, result);
    }
    let Some(answered) = answered else {
        let why = failure.unwrap_or_default();
        return step_done(app, &id, Err(why)).into_iter().collect();
    };
    show_in_block(app, &id);
    // After `show_result`, so "Request completed." cannot hide them; a cookie problem
    // goes over a directive note.
    if let Some(note) = answered.note {
        set_status(app, note);
    }
    let stored = report_cookies(app, answered.stored);
    let handled = answered
        .after
        .iter()
        .any(|effect| matches!(effect.io, Io::RunHandlers { .. }));
    // With handlers to run, the block that sent it goes on once they have.
    let next = match handled {
        true => None,
        false => step_done(app, &id, Ok(())),
    };
    answered
        .recorded
        .into_iter()
        .chain(stored)
        .chain(answered.after)
        .chain(next)
        .collect()
}

/// What a response sets going: its history entry, storing its cookies (reported once the
/// response shows), then its handlers and its `>>` save.
struct Answered {
    /// The status line for its first `# @` line reqtuitui doesn't act on.
    note: Option<String>,
    recorded: Option<Effect>,
    stored: Result<(Vec<Effect>, Vec<String>), CookieError>,
    after: Vec<Effect>,
}

/// The effects of request `id`'s `response`, saved where `save` says.
fn answered(
    app: &mut App,
    id: &str,
    response: &ApiResponse,
    save: Option<crate::models::SaveTo>,
) -> Answered {
    let directives = sent_directives(app, id);
    Answered {
        note: show_directive_notes(app, id, &directives),
        // `@no-log` keeps it out of history.
        recorded: record_history(app, id, response).filter(|_| !directives.no_log),
        after: run_handlers(app, id, response)
            .into_iter()
            .chain(save.map(|save| save_response(id, save, response)))
            .collect(),
        stored: store_response(app, id, response, !directives.no_cookie_jar),
    }
}

/// The directives of request `id` as the tree has them; none once it is gone.
fn sent_directives(app: &App, id: &str) -> crate::directives::Directives {
    history::find(&app.root_collection, id)
        .map(|(_, request)| (*request.directives).clone())
        .unwrap_or_default()
}

/// Puts a note for each `# @` line of request `id` that reqtuitui doesn't act on where its
/// handlers' results show; returns the status line for the first.
fn show_directive_notes(
    app: &mut App,
    id: &str,
    directives: &crate::directives::Directives,
) -> Option<String> {
    let notes = crate::directives::notes(directives);
    let status = format!("📝 {}", notes.first()?);
    let shown = app.handler_results.remove(id).map(|o| o.logs);
    let logs = shown.into_iter().flatten().chain(notes).collect();
    let shown = handler::after_logs(logs, None).expect("there are notes to show");
    app.handler_results.insert(id.to_string(), shown);
    Some(status)
}

/// Puts what request `id`'s pre-request scripts logged for this send where its handlers'
/// results show, for its handlers to add theirs to.
fn show_pre_request_logs(app: &mut App, id: &str) {
    if let Some(logs) = app.pre_request_logs.remove(id) {
        let shown = handler::after_logs(logs, None);
        app.handler_results
            .extend(shown.map(|outcome| (id.to_string(), outcome)));
    }
}

/// Saves `response`'s body where its request's `>>` line said.
fn save_response(id: &str, save: crate::models::SaveTo, response: &ApiResponse) -> Effect {
    let id = id.to_string();
    Effect::new(
        Io::SaveResponse {
            save,
            bytes: response.bytes().into(),
        },
        Then::SavedByRequest { id },
    )
}

/// Runs request `id`'s response handlers for `response`, if it has any and is still in
/// the tree. They run after the response is shown, so a slow one never holds it back.
fn run_handlers(app: &App, id: &str, response: &ApiResponse) -> Option<Effect> {
    let (_, req) = history::find(&app.root_collection, id)?;
    if req.response_handlers.is_empty() {
        return None;
    }
    // Handler files are found from the request's folder, as the worker reads from the
    // working directory.
    let handlers =
        request_paths::rebase_request(req.clone(), crate::WORKSPACE_ROOT).response_handlers;
    Some(Effect::new(
        Io::RunHandlers {
            id: id.to_string(),
            handlers,
            response: Box::new(response.clone()),
            scope: handler_scope(app, id),
        },
        Then::Nothing,
    ))
}

/// What the handlers of request `id`'s latest send run with.
pub fn handler_scope(app: &App, id: &str) -> Scope {
    Scope {
        globals: app.globals.clone(),
        sent: app.sent.get(id).cloned().unwrap_or_default(),
    }
}

/// The effects of storing a response's cookies, putting any failure, or any cookie the
/// jar would not take, in the status line.
fn report_cookies(
    app: &mut App,
    stored: Result<(Vec<Effect>, Vec<String>), CookieError>,
) -> Vec<Effect> {
    match stored {
        Ok((effects, rejected)) => {
            if let Some(message) = rejected_message(&rejected) {
                set_status(app, message);
            }
            effects
        }
        Err(e) => {
            set_status(app, format!("❌ Response cookies not stored: {e}"));
            vec![]
        }
    }
}

/// The status line for cookies a response set that were not stored: the first reason,
/// and how many more.
fn rejected_message(rejected: &[String]) -> Option<String> {
    let first = rejected.first()?;
    let more = match rejected.len() - 1 {
        0 => String::new(),
        n => format!(" (and {n} more)"),
    };
    Some(format!("🍪 Cookie not stored: {first}{more}"))
}

/// Adds the response to its request's history, if the request is still in the tree.
fn record_history(app: &App, id: &str, response: &ApiResponse) -> Option<Effect> {
    let (key, req) = history::find(&app.root_collection, id)?;
    let entry = history::entry(req.method.clone(), response, app.clock);
    Some(Effect::new(
        Io::RecordHistory(key, Box::new(entry)),
        Then::ReportFailure {
            failed: "❌ History not saved",
        },
    ))
}

/// Keeps the response and, if `use_jar`, stores its `Set-Cookie` cookies in the jar, under
/// the rules of the URL that set them (the final URL after redirects); returns the effects
/// and why each cookie that was not stored was left out.
///
/// Runs on the UI thread, never the worker, so two requests in flight cannot lose each
/// other's cookies.
fn store_response(
    app: &mut App,
    id: &str,
    response: &ApiResponse,
    use_jar: bool,
) -> Result<(Vec<Effect>, Vec<String>), CookieError> {
    app.responses.insert(id.to_string(), response.clone());
    if !use_jar {
        return Ok((vec![], vec![]));
    }
    let (jar, rejected) =
        app.cookie_jar
            .clone()
            .store_from_headers(&response.headers, &response.url, app.clock)?;
    let changed = jar != app.cookie_jar;
    app.cookie_jar = jar;
    // Only failure is reported: on success "Request completed." stays in the status line.
    let save = changed.then(|| {
        Effect::new(
            Io::SaveCookies,
            Then::ReportFailure {
                failed: "❌ Failed to save cookies",
            },
        )
    });
    Ok((save.into_iter().collect(), rejected))
}

fn show_result(app: &mut App, result: Result<ApiResponse, String>) {
    app.is_loading = false;
    match result {
        Ok(response) => {
            app.active_response = Some(response);
            set_status(app, "✅ Request completed.");
        }
        Err(e) => set_status(app, format!("❌ Request failed: {e}")),
    }
}

// -----------------------------------------
// Editor text parsers
// -----------------------------------------

/// `Key: Value` lines, split at the first colon, a repeated name merged by
/// [`headers::merge`]; see [`named_lines`] for the lines skipped and refused.
pub fn parse_headers_from_ui(lines: &[String]) -> Result<HashMap<String, String>, String> {
    Ok(headers::merge(named_lines(lines, ':', "header")?))
}

/// Each line split at its first `sep` into a trimmed name and value. Blank lines and `#`
/// comments are skipped; any other line without a name before `sep` is an error naming
/// it, as skipping it would lose what the user typed without a word.
fn named_lines(lines: &[String], sep: char, what: &str) -> Result<Vec<(String, String)>, String> {
    lines
        .iter()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| match line.split_once(sep) {
            Some((name, value)) if !name.trim().is_empty() => {
                Ok((name.trim().to_string(), value.trim().to_string()))
            }
            _ => Err(format!("{what} line {line:?} needs a name, then '{sep}'")),
        })
        .collect()
}

/// The line in the variables editor that starts the secrets: variables above it go to the
/// shared env file, those below it to the git-ignored private one.
pub const PRIVATE_MARKER: &str = "# private: http-client.private.env.json, kept out of git";

/// The variables editor's text for `env`: shared variables, the marker, then secrets.
fn variables_text(env: &Environment) -> Vec<String> {
    let line = |v: &EnvVariable| format!("{}={}", v.key, v.value);
    let (secret, shared): (Vec<_>, Vec<_>) = env.variables.iter().partition(|v| v.private);
    let shared = shared.into_iter().map(line);
    let secret = secret.into_iter().map(line);
    shared
        .chain([PRIVATE_MARKER.to_string()])
        .chain(secret)
        .collect()
}

/// `KEY=VALUE` lines, split at the first `=`, all enabled; lines after the first one
/// starting with `# private` are secrets. See [`named_lines`] for the lines skipped and
/// refused.
pub fn parse_env_vars_from_ui(lines: &[String]) -> Result<Vec<EnvVariable>, String> {
    let marker = lines
        .iter()
        .position(|line| line.trim_start().starts_with("# private"))
        .unwrap_or(lines.len());
    let (shared, secret) = lines.split_at(marker);
    let secret = secret.get(1..).unwrap_or_default();
    Ok(env_vars(shared, false)?
        .chain(env_vars(secret, true)?)
        .collect())
}

fn env_vars(lines: &[String], private: bool) -> Result<impl Iterator<Item = EnvVariable>, String> {
    let vars = named_lines(lines, '=', "variable")?;
    Ok(vars.into_iter().map(move |(key, value)| EnvVariable {
        key,
        value,
        enabled: true,
        private,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{Collection, CollectionItem};
    use crate::vim::Mode;
    use crossterm::event::KeyModifiers;
    use proptest::prelude::*;
    use tui_textarea::TextArea;

    // --- Fixtures ---

    fn request(id: &str, name: &str, method: HttpMethod, body_type: BodyType) -> ApiRequest {
        ApiRequest {
            in_place: Default::default(),
            imports: vec![],
            id: id.to_string(),
            name: name.to_string(),
            url: format!("http://h/{id}"),
            method,
            headers: HashMap::from([("Accept".to_string(), "*/*".to_string())]),
            response_handlers: vec![],
            pre_request: vec![],
            body: RequestBody {
                body_type,
                content: Some("{}".to_string()),
            },
            save_to: None,
            directives: Default::default(),
        }
    }

    fn env(name: &str) -> Environment {
        Environment {
            client_certificate: None,
            structured: Default::default(),
            auth: Default::default(),
            accept_invalid_certs: false,
            id: format!("e-{name}"),
            name: name.to_string(),
            variables: vec![EnvVariable {
                key: "base".to_string(),
                value: "http://h".to_string(),
                enabled: true,
                private: false,
            }],
        }
    }

    /// Sidebar rows: 0 = request r1, 1 = folder f1 (collapsed, holds request r2).
    fn app() -> App<'static> {
        let root = Collection {
            id: "root".to_string(),
            name: "Root".to_string(),
            description: None,
            items: vec![
                CollectionItem::Request(request("r1", "One", HttpMethod::GET, BodyType::None)),
                CollectionItem::Folder(Folder {
                    id: "f1".to_string(),
                    name: "Folder".to_string(),
                    items: vec![CollectionItem::Request(request(
                        "r2",
                        "Two",
                        HttpMethod::POST,
                        BodyType::RawJson,
                    ))],
                }),
            ],
        };
        let mut app = App::new(root, vec![env("Dev"), env("Prod")]);
        app.sync_ui_to_selected_node();
        app.status_message = None;
        app
    }

    fn empty_app() -> App<'static> {
        let root = Collection {
            id: "root".to_string(),
            name: "Root".to_string(),
            description: None,
            items: vec![],
        };
        let mut app = App::new(root, vec![]);
        app.status_message = None;
        app
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ch(c: char) -> KeyEvent {
        key(KeyCode::Char(c))
    }

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    fn shift(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::SHIFT)
    }

    fn status<'a>(app: &'a App) -> &'a str {
        app.status_message.as_deref().unwrap_or("")
    }

    fn type_text(app: &mut App, text: &str) {
        for c in text.chars() {
            assert!(step(app, ch(c)).is_empty());
        }
    }

    fn tree_request(app: &App, id: &str) -> ApiRequest {
        fn find(items: &[CollectionItem], id: &str) -> Option<ApiRequest> {
            items.iter().find_map(|item| match item {
                CollectionItem::Request(r) if r.id == id => Some(r.clone()),
                CollectionItem::Request(_) => None,
                CollectionItem::Folder(f) => find(&f.items, id),
            })
        }
        find(&app.root_collection.items, id).expect("request in tree")
    }

    /// A response from `http://localhost/` with `set_cookies` as its `Set-Cookie` headers.
    fn response(body: &str, set_cookies: &[&str]) -> ApiResponse {
        ApiResponse {
            stream: None,
            messages: None,
            status_code: 200,
            headers: set_cookies
                .iter()
                .map(|c| ("set-cookie".to_string(), c.to_string()))
                .collect(),
            body: body.to_string(),
            duration_ms: 1,
            url: "http://localhost/".to_string(),
            raw: None,
        }
    }

    fn jar(lines: &[&str]) -> CookieJar {
        CookieJar::from_lines(lines.iter().copied(), 0).unwrap()
    }

    /// `effects` without those that record history.
    fn without_history(effects: Vec<Effect>) -> Vec<Effect> {
        effects
            .into_iter()
            .filter(|e| !matches!(e.io, Io::RecordHistory(..)))
            .collect()
    }

    /// The single effect in `effects`.
    /// F6 in `focus`: the text and extension it hands to the editor.
    fn f6(app: &mut App, focus: Focus) -> (String, &'static str, TextBox) {
        app.focus = focus;
        let effect = only(step(app, key(KeyCode::F(6))));
        match (effect.io, effect.then) {
            (Io::EditText { text, extension }, Then::ReplaceText(text_box)) => {
                assert!(
                    Io::EditText {
                        text: String::new(),
                        extension
                    }
                    .takes_the_terminal()
                );
                (text, extension, text_box)
            }
            other => panic!("expected an edit, got {other:?}"),
        }
    }

    #[test]
    fn f6_hands_the_focused_editors_text_to_the_editor_as_its_kind_of_file() {
        let mut app = app();
        app.headers_input = tui_textarea::TextArea::from(["A: 1", "B: 2"]);
        assert_eq!(
            f6(&mut app, Focus::HeadersEditor),
            ("A: 1\nB: 2".into(), "txt", TextBox::Headers)
        );
        app.body_input = tui_textarea::TextArea::from(["{", "}"]);
        assert_eq!(
            f6(&mut app, Focus::BodyEditor),
            ("{\n}".into(), "txt", TextBox::Body),
            "a body of type None is text"
        );
        let mut req = tree_request(&app, "r1");
        req.body.body_type = BodyType::RawJson;
        app.update_request_in_tree(&req);
        assert_eq!(f6(&mut app, Focus::BodyEditor).1, "json");
        assert_eq!(
            f6(&mut app, Focus::HeadersEditor).1,
            "txt",
            "headers stay text whatever the body is"
        );
    }

    #[test]
    fn f6_elsewhere_says_where_it_works() {
        let mut app = app();
        for focus in [Focus::Sidebar, Focus::UrlBar, Focus::Response] {
            app.focus = focus;
            assert!(step(&mut app, key(KeyCode::F(6))).is_empty());
            assert_eq!(
                status(&app),
                "❗ F6 edits the Params, Headers or Body editor: focus one first."
            );
        }
        assert!(!Io::SaveCollection.takes_the_terminal());
    }

    #[test]
    fn the_edited_text_replaces_the_editors_and_a_failure_keeps_it() {
        let mut app = app();
        app.body_input = tui_textarea::TextArea::from(["old"]);
        after(
            &mut app,
            Then::ReplaceText(TextBox::Body),
            Err("\"vi\" exit status: 1".into()),
        );
        assert_eq!(app.body_input.lines(), ["old"]);
        assert_eq!(
            status(&app),
            "❌ Not edited, the text is kept: \"vi\" exit status: 1"
        );

        after(
            &mut app,
            Then::ReplaceText(TextBox::Body),
            Ok(Output::Text("{\n  \"a\": 1\n}\n".into())),
        );
        assert_eq!(app.body_input.lines(), ["{", "  \"a\": 1", "}"]);
        assert_eq!(status(&app), "📝 Edited in your editor. (Ctrl+S to save)");

        after(
            &mut app,
            Then::ReplaceText(TextBox::Headers),
            Ok(Output::Text(String::new())),
        );
        assert_eq!(
            app.headers_input.lines(),
            [""],
            "an emptied file empties the editor"
        );
    }

    #[test]
    fn f6_edits_the_params_and_the_url_follows() {
        let mut app = app();
        app.url_input = tui_input::Input::new("http://h/r1?a=1&b=x%20y".into());
        app.params_input = tui_textarea::TextArea::new(query::lines(app.url_input.value()));
        assert_eq!(
            f6(&mut app, Focus::ParamsEditor),
            ("a=1\nb=x y".into(), "txt", TextBox::Params)
        );
        after(
            &mut app,
            Then::ReplaceText(TextBox::Params),
            Ok(Output::Text("a=2\nq=hello world\n".into())),
        );
        assert_eq!(app.params_input.lines(), ["a=2", "q=hello world"]);
        assert_eq!(app.url_input.value(), "http://h/r1?a=2&q=hello%20world");
    }

    fn only(mut effects: Vec<Effect>) -> Effect {
        assert_eq!(effects.len(), 1, "{effects:?}");
        effects.remove(0)
    }

    fn assert_report(effect: &Effect, want_ok: &str, want_failed: &str) {
        match &effect.then {
            Then::Report { ok, failed } => {
                assert_eq!(ok, want_ok);
                assert_eq!(*failed, want_failed);
            }
            other => panic!("expected Report, got {other:?}"),
        }
    }

    // --- after ---

    #[test]
    fn after_nothing_changes_nothing() {
        let mut app = app();
        after(&mut app, Then::Nothing, Err("boom".into()));
        assert_eq!(app.status_message, None);
    }

    #[test]
    fn after_report_shows_ok_or_prefixed_error() {
        let mut app = app();
        let then = || Then::Report {
            ok: "done".into(),
            failed: "bad",
        };
        after(&mut app, then(), Ok(Output::Nothing));
        assert_eq!(status(&app), "done");
        after(&mut app, then(), Err("disk".into()));
        assert_eq!(status(&app), "bad: disk");
    }

    #[test]
    fn after_select_created_selects_only_on_success() {
        let mut app = app();
        let then = || Then::SelectCreated {
            id: "f1".into(),
            ok: "made",
            failed: "no",
        };
        after(&mut app, then(), Err("disk".into()));
        assert_eq!((app.selected_node_idx, status(&app)), (0, "no: disk"));
        after(&mut app, then(), Ok(Output::Nothing));
        assert_eq!((app.selected_node_idx, status(&app)), (1, "made"));
    }

    #[test]
    fn after_add_environment_adds_and_activates_only_on_success() {
        let mut app = app();
        after(
            &mut app,
            Then::AddEnvironment(env("New")),
            Err("disk".into()),
        );
        assert_eq!(app.environments.len(), 2);
        assert_eq!(status(&app), "❌ Failed to save environment: disk");

        after(
            &mut app,
            Then::AddEnvironment(env("New")),
            Ok(Output::Nothing),
        );
        assert_eq!(app.environments.len(), 3);
        assert_eq!(app.active_env_idx, Some(2));
        assert_eq!(status(&app), "🌍 New environment created!");
    }

    // --- Popups ---

    #[test]
    fn open_popup_takes_keys_before_shortcuts_and_panes() {
        let mut app = app();
        app.cookie_popup_open = true;
        app.env_popup_open = true;
        // Tab would move focus, and 'q' would quit from the sidebar, if they weren't captured.
        step(&mut app, key(KeyCode::Tab));
        step(&mut app, ch('q'));
        assert!(app.focus == Focus::Sidebar);
        assert!(!matches!(app.current_screen, CurrentScreen::Exiting));
        assert!(
            app.env_popup_open,
            "the cookie popup is first, so it got the keys"
        );
    }

    #[test]
    fn cookie_popup_saves_typed_cookies() {
        let mut app = app();
        step(&mut app, ctrl('g'));
        assert!(app.cookie_popup_open);
        type_text(&mut app, " api.example.com sid=1 ");
        app.cookie_input.insert_newline();
        type_text(&mut app, "# a comment");

        let effect = only(step(&mut app, ctrl('s')));
        assert!(matches!(effect.io, Io::SaveCookies));
        assert!(!app.cookie_popup_open);
        after(&mut app, effect.then, Ok(Output::Nothing));
        assert_eq!(status(&app), "🍪 Cookie Jar saved!");
        assert_eq!(app.cookie_jar, jar(&["api.example.com sid=1"]));
    }

    #[test]
    fn cookie_popup_keeps_a_bad_line_open_and_names_it() {
        let mut app = app();
        step(&mut app, ctrl('g'));
        type_text(&mut app, "sid=1");

        assert!(step(&mut app, ctrl('s')).is_empty());

        assert!(app.cookie_popup_open, "the typed text is not lost");
        assert!(app.cookie_jar.cookies().is_empty());
        assert!(
            status(&app).starts_with("❌ Cookie Jar not saved: line 1"),
            "{}",
            status(&app)
        );
    }

    #[test]
    fn cookie_popup_esc_closes_without_saving() {
        let mut app = app();
        app.cookie_jar = jar(&["example.com a=1"]);
        step(&mut app, ctrl('g'));
        assert_eq!(app.cookie_input.lines(), ["example.com a=1; Path=/"]);
        type_text(&mut app, "x");
        assert!(step(&mut app, key(KeyCode::Esc)).is_empty());
        assert!(!app.cookie_popup_open);
        assert_eq!(app.cookie_jar, jar(&["example.com a=1"]));
    }

    #[test]
    fn import_popup_adds_parsed_request() {
        let mut app = app();
        step(&mut app, ctrl('o'));
        assert!(app.import_popup_open);
        type_text(&mut app, "curl -X POST http://x/y");

        let effect = only(step(&mut app, ctrl('s')));
        assert!(matches!(effect.io, Io::SaveCollection));
        assert!(!app.import_popup_open);
        after(&mut app, effect.then, Ok(Output::Nothing));
        assert_eq!(status(&app), "🚀 Successfully imported cURL command!");
        assert_eq!(app.get_visible_nodes().len(), 3);
    }

    #[test]
    fn import_popup_reports_parse_errors() {
        let mut app = app();
        step(&mut app, ctrl('o'));
        type_text(&mut app, "wget x");
        assert!(step(&mut app, ctrl('s')).is_empty());
        assert!(!app.import_popup_open);
        assert!(
            status(&app).starts_with("❌ Import Failed: "),
            "{}",
            status(&app)
        );
        assert_eq!(app.get_visible_nodes().len(), 2);
    }

    #[test]
    fn import_popup_esc_cancels() {
        let mut app = app();
        step(&mut app, ctrl('o'));
        assert!(step(&mut app, key(KeyCode::Esc)).is_empty());
        assert!(!app.import_popup_open);
    }

    #[test]
    fn env_popup_navigation_is_clamped_to_its_rows() {
        let mut app = app();
        step(&mut app, ctrl('e'));
        assert!((app.env_popup_open, app.env_popup_selected_idx) == (true, 0));
        for k in [key(KeyCode::Up), ch('k')] {
            step(&mut app, k);
            assert_eq!(app.env_popup_selected_idx, 0);
        }
        for (k, want) in [(key(KeyCode::Down), 1), (ch('j'), 2), (ch('j'), 2)] {
            step(&mut app, k);
            assert_eq!(app.env_popup_selected_idx, want);
        }
        step(&mut app, ch('k'));
        assert_eq!(app.env_popup_selected_idx, 1);
        step(&mut app, ch('z')); // ignored
        assert_eq!(app.env_popup_selected_idx, 1);
        step(&mut app, key(KeyCode::Esc));
        assert!(!app.env_popup_open);
    }

    #[test]
    fn c_in_the_env_popup_toggles_certificate_checks_and_saves() {
        let mut app = app();
        step(&mut app, ctrl('e'));
        step(&mut app, ch('j'));
        step(&mut app, ch('j')); // Prod

        let effect = only(step(&mut app, ch('c')));
        assert!(app.environments[1].accept_invalid_certs);
        assert!(matches!(
            &effect.io,
            Io::SaveEnvironment(env) if env.name == "Prod" && env.accept_invalid_certs
        ));
        assert_report(
            &effect,
            "🔓 Certificate checks off for Prod",
            "❌ Failed to save environment",
        );

        let effect = only(step(&mut app, ch('c')));
        assert!(!app.environments[1].accept_invalid_certs);
        assert_report(
            &effect,
            "🔒 Certificate checks on for Prod",
            "❌ Failed to save environment",
        );
        assert!(
            !app.environments[0].accept_invalid_certs,
            "others untouched"
        );
        assert!(app.env_popup_open, "the popup stays open");
    }

    #[test]
    fn no_environment_has_no_certificate_setting_to_toggle() {
        let mut app = app();
        step(&mut app, ctrl('e'));

        assert!(step(&mut app, ch('c')).is_empty());

        assert_eq!(
            status(&app),
            "❗ 'No Environment' always checks certificates."
        );
        assert!(app.environments.iter().all(|e| !e.accept_invalid_certs));
    }

    #[test]
    fn env_popup_enter_switches_or_clears_environment() {
        let mut app = app();
        step(&mut app, ctrl('e'));
        step(&mut app, ch('j'));
        step(&mut app, ch('j'));
        step(&mut app, key(KeyCode::Enter));
        assert_eq!(app.active_env_idx, Some(1));
        assert_eq!(status(&app), "🌍 Switched to environment: Prod");
        assert!(!app.env_popup_open);

        step(&mut app, ctrl('e'));
        assert_eq!(
            app.env_popup_selected_idx, 2,
            "starts on the active environment"
        );
        step(&mut app, ch('k'));
        step(&mut app, ch('k'));
        step(&mut app, key(KeyCode::Enter));
        assert_eq!(app.active_env_idx, None);
        assert_eq!(status(&app), "🌍 Environment cleared.");
    }

    #[test]
    fn new_environment_is_added_once_saved() {
        let mut app = app();
        step(&mut app, ctrl('e'));
        step(&mut app, ch('n'));
        assert!(!app.env_popup_open && app.new_env_popup_open);
        type_text(&mut app, "Stage");

        let effect = only(step(&mut app, key(KeyCode::Enter)));
        assert!(!app.new_env_popup_open);
        let (Io::SaveEnvironment(saved), Then::AddEnvironment(added)) = (effect.io, effect.then)
        else {
            panic!("expected SaveEnvironment + AddEnvironment");
        };
        assert_eq!((saved.name.as_str(), added.id.as_str()), ("Stage", "Stage"));
        assert_eq!(
            app.environments.len(),
            2,
            "not added before the save succeeds"
        );
    }

    #[test]
    fn a_new_environment_needs_a_new_name_not_starting_with_a_dollar() {
        let taken = app().environments[0].name.clone();
        for (name, problem) in [
            ("  ", "❗ An environment needs a name."),
            ("$shared", "❗ Environment names can't start with '$'."),
            (
                taken.as_str(),
                "❗ An environment with that name exists already.",
            ),
        ] {
            let mut app = app();
            step(&mut app, ctrl('e'));
            step(&mut app, ch('n'));
            type_text(&mut app, name);
            assert!(step(&mut app, key(KeyCode::Enter)).is_empty(), "{name:?}");
            assert_eq!(status(&app), problem);
            assert!(
                app.new_env_popup_open,
                "the popup stays open to fix the name"
            );
        }
    }

    #[test]
    fn new_environment_esc_cancels() {
        let mut app = app();
        app.new_env_popup_open = true;
        assert!(step(&mut app, key(KeyCode::Esc)).is_empty());
        assert!(!app.new_env_popup_open);
    }

    #[test]
    fn env_vars_cannot_be_edited_for_no_environment() {
        let mut app = app();
        step(&mut app, ctrl('e'));
        step(&mut app, ch('v'));
        assert!(!app.env_var_popup_open);
        assert_eq!(
            status(&app),
            "❗ Cannot edit variables for 'No Environment'."
        );
    }

    #[test]
    fn env_var_editor_saves_selected_environment() {
        let mut app = app();
        step(&mut app, ctrl('e'));
        step(&mut app, ch('j'));
        step(&mut app, ch('v'));
        assert!(app.env_var_popup_open);
        assert_eq!(app.env_var_input.lines(), ["base=http://h", PRIVATE_MARKER]);
        app.env_var_input = tui_textarea::TextArea::default();
        type_text(&mut app, "token = abc");

        let effect = only(step(&mut app, ctrl('s')));
        assert_report(
            &effect,
            "✅ Variables saved for Dev",
            "❌ Failed to save variables",
        );
        let Io::SaveEnvironment(saved) = effect.io else {
            panic!("expected SaveEnvironment");
        };
        assert_eq!(saved.variables[0].key, "token");
        assert_eq!(app.environments[0].variables[0].value, "abc");
        assert!(!app.env_var_popup_open);
    }

    #[test]
    fn env_var_editor_esc_discards() {
        let mut app = app();
        app.env_var_popup_open = true;
        assert!(step(&mut app, key(KeyCode::Esc)).is_empty());
        assert!(!app.env_var_popup_open);
        assert_eq!(app.environments[0].variables[0].key, "base");
    }

    #[test]
    fn rename_renames_selected_node() {
        let mut app = app();
        step(&mut app, ctrl('r'));
        assert!(app.rename_popup_open);
        assert_eq!(app.rename_input.value(), "One");
        type_text(&mut app, "!");

        let effect = only(step(&mut app, key(KeyCode::Enter)));
        assert_report(&effect, "✅ Node renamed successfully.", "❌ Save failed");
        assert!(!app.rename_popup_open);
        assert_eq!(tree_request(&app, "r1").name, "One!");
    }

    #[test]
    fn rename_esc_cancels_and_needs_a_node() {
        let mut app = app();
        step(&mut app, ctrl('r'));
        assert!(step(&mut app, key(KeyCode::Esc)).is_empty());
        assert!(!app.rename_popup_open);

        let mut empty = empty_app();
        step(&mut empty, ctrl('r'));
        assert!(!empty.rename_popup_open);
        empty.rename_popup_open = true;
        assert!(step(&mut empty, key(KeyCode::Enter)).is_empty());
    }

    // --- Shortcuts ---

    #[test]
    fn scroll_keys_move_the_response() {
        let mut app = app();
        for k in [key(KeyCode::PageDown), ctrl('d'), shift(KeyCode::Down)] {
            step(&mut app, k);
        }
        assert_eq!(app.response_viewer.scroll, 9);
        for k in [key(KeyCode::PageUp), ctrl('u'), shift(KeyCode::Up)] {
            step(&mut app, k);
        }
        assert_eq!(app.response_viewer.scroll, 0);
    }

    fn quitting(app: &App) -> bool {
        matches!(app.current_screen, CurrentScreen::Exiting)
    }

    #[test]
    fn ctrl_c_quits_from_every_pane_and_popup() {
        let opens: [fn(&mut App); 9] = [
            |_| {},
            |app| app.focus = Focus::UrlBar,
            |app| app.focus = Focus::BodyEditor,
            |app| app.focus = Focus::Response,
            |app| app.cookie_popup_open = true,
            |app| app.rename_popup_open = true,
            |app| app.env_popup_open = true,
            |app| {
                step(app, ch('a'));
            },
            |app| {
                step(app, key(KeyCode::F(1)));
            },
        ];
        for open in opens {
            let mut app = app();
            open(&mut app);
            assert!(!quitting(&app));
            step(&mut app, ctrl('c'));
            assert!(quitting(&app));
        }
    }

    #[test]
    fn c_copies_the_response_only_in_the_response_pane() {
        let mut app = app();
        app.active_response = Some(response("body", &[]));
        app.focus = Focus::Response;
        assert!(matches!(
            only(step(&mut app, ch('c'))).io,
            Io::CopyToClipboard(_)
        ));
        app.focus = Focus::UrlBar;
        app.url_input = tui_input::Input::default();
        assert!(step(&mut app, ch('c')).is_empty());
        assert_eq!(app.url_input.value(), "c");
    }

    /// The write an effect asks for: its path, bytes and whether it may replace a file.
    fn write(effect: Effect) -> (String, Vec<u8>, bool) {
        match (effect.io, effect.then) {
            (
                Io::WriteFile {
                    path,
                    bytes,
                    replace,
                },
                Then::SavedResponse,
            ) => (path, bytes.to_vec(), replace),
            other => panic!("expected a write, got {other:?}"),
        }
    }

    /// A PNG response from `url`, its body not valid UTF-8.
    fn png(url: &str) -> ApiResponse {
        ApiResponse {
            headers: vec![("Content-Type".into(), "image/png".into())],
            url: url.into(),
            body: "\u{FFFD}PNG".into(),
            raw: Some(vec![0x89, b'P', b'N', b'G']),
            ..response("", &[])
        }
    }

    #[test]
    fn s_in_the_response_pane_and_f7_anywhere_open_the_save_with_a_name_from_the_url() {
        let mut app = app();
        app.focus = Focus::Response;
        assert!(step(&mut app, ch('s')).is_empty());
        assert_eq!(status(&app), "No response to save.");
        assert!(app.save_form.is_none());

        app.active_response = Some(png("https://x.io/img/logo"));
        step(&mut app, ch('s'));
        let form = app.save_form.take().expect("the save popup is open");
        assert_eq!(form.path(), "logo.png");
        assert_eq!(
            &*form.bytes,
            &[0x89, b'P', b'N', b'G'],
            "the bytes as received"
        );

        app.focus = Focus::UrlBar;
        app.url_input = tui_input::Input::default();
        step(&mut app, ch('s'));
        assert!(app.save_form.is_none(), "s types in the URL bar");
        assert_eq!(app.url_input.value(), "s");
        step(&mut app, key(KeyCode::F(7)));
        assert!(app.save_form.is_some());
    }

    #[test]
    fn enter_writes_a_new_file_and_a_file_in_the_way_is_replaced_only_after_yes() {
        let mut app = app();
        app.focus = Focus::Response;
        app.active_response = Some(png("https://x.io/a"));
        step(&mut app, ch('s'));
        step(&mut app, ch('2'));
        assert_eq!(
            write(only(step(&mut app, key(KeyCode::Enter)))),
            ("a.png2".into(), vec![0x89, b'P', b'N', b'G'], false)
        );

        after(&mut app, Then::SavedResponse, Ok(Output::Exists));
        assert!(app.save_form.as_ref().is_some_and(SaveForm::replaces));
        assert!(
            step(&mut app, ch('x')).is_empty(),
            "the question takes no typing"
        );
        step(&mut app, ch('n'));
        assert!(app.save_form.as_ref().is_some_and(|f| !f.replaces()));
        assert_eq!(
            app.save_form.as_ref().unwrap().path(),
            "a.png2",
            "the path is kept"
        );

        step(&mut app, key(KeyCode::Enter));
        after(&mut app, Then::SavedResponse, Ok(Output::Exists));
        assert!(write(only(step(&mut app, ch('y')))).2, "y replaces");
        after(&mut app, Then::SavedResponse, Ok(Output::Nothing));
        assert!(app.save_form.is_none());
        assert_eq!(status(&app), "💾 Saved 4 bytes to a.png2");
    }

    #[test]
    fn a_failed_write_says_where_and_why_and_keeps_the_path_to_change() {
        let mut app = app();
        app.active_response = Some(response("{}", &[]));
        step(&mut app, key(KeyCode::F(7)));
        after(
            &mut app,
            Then::SavedResponse,
            Err("Permission denied (os error 13)".into()),
        );
        assert_eq!(
            status(&app),
            "❌ Not saved to localhost: Permission denied (os error 13)"
        );
        assert!(app.save_form.as_ref().is_some_and(|f| !f.replaces()));

        let form = app.save_form.as_mut().unwrap();
        form.path = tui_input::Input::default();
        assert!(step(&mut app, key(KeyCode::Enter)).is_empty());
        assert_eq!(status(&app), "❗ Type the path to save the response to.");
        step(&mut app, key(KeyCode::Esc));
        assert!(app.save_form.is_none());
        after(&mut app, Then::SavedResponse, Ok(Output::Nothing));
        assert!(
            app.save_form.is_none(),
            "a late result after Esc changes nothing"
        );
    }

    #[test]
    fn a_pasted_path_goes_into_the_save_field() {
        let mut app = app();
        app.active_response = Some(response("{}", &[]));
        step(&mut app, key(KeyCode::F(7)));
        app.save_form.as_mut().unwrap().path = tui_input::Input::default();
        paste_text(&mut app, "~/out/x.json");
        assert_eq!(app.save_form.as_ref().unwrap().path(), "~/out/x.json");
    }

    #[test]
    fn question_mark_opens_help_on_the_focused_pane_and_types_in_text() {
        let mut app = app();
        step(&mut app, ch('?'));
        let layers = vec![Context::Sidebar, Context::Panes, Context::Always];
        assert_eq!(app.help, Some(HelpView { layers, scroll: 0 }));
        step(&mut app, ch('?'));
        assert_eq!(app.help, None);
        app.focus = Focus::UrlBar;
        app.url_input = tui_input::Input::default();
        step(&mut app, ch('?'));
        assert_eq!(app.help, None);
        assert_eq!(app.url_input.value(), "?");
    }

    #[test]
    fn f1_opens_help_on_the_open_popup() {
        let mut app = app();
        app.cookie_popup_open = true;
        step(&mut app, key(KeyCode::F(1)));
        let layers = vec![Context::CookieJar, Context::Always];
        assert_eq!(app.help, Some(HelpView { layers, scroll: 0 }));
        step(&mut app, key(KeyCode::F(1)));
        assert_eq!(app.help, None);
        assert!(app.cookie_popup_open);
    }

    #[test]
    fn help_takes_every_key_until_closed() {
        for close in [key(KeyCode::Esc), ch('q'), ch('?'), key(KeyCode::F(1))] {
            let mut app = app();
            step(&mut app, key(KeyCode::F(1)));
            step(&mut app, ch('e'));
            step(&mut app, key(KeyCode::Tab));
            assert_eq!(app.focus, Focus::Sidebar);
            assert!(!quitting(&app));
            step(&mut app, close);
            assert_eq!(app.help, None);
        }
    }

    #[test]
    fn help_scrolls_between_its_first_line_and_its_last() {
        let mut app = app();
        step(&mut app, key(KeyCode::F(1)));
        step(&mut app, ch('k'));
        assert_eq!(app.help.as_ref().unwrap().scroll, 0);
        step(&mut app, ch('j'));
        step(&mut app, key(KeyCode::Down));
        assert_eq!(app.help.as_ref().unwrap().scroll, 2);
        for _ in 0..500 {
            step(&mut app, ch('j'));
        }
        let help = app.help.clone().unwrap();
        assert_eq!(help.scroll, app.keymap.help_height(&help.layers) - 1);
        step(&mut app, key(KeyCode::Up));
        assert_eq!(app.help.unwrap().scroll, help.scroll - 1);
    }

    #[test]
    fn scrolling_with_no_help_open_does_nothing() {
        let mut app = app();
        assert!(scroll_help(&mut app, 1).is_empty());
        assert_eq!(app.help, None);
    }

    #[test]
    fn help_takes_no_paste() {
        let mut app = app();
        app.focus = Focus::UrlBar;
        app.url_input = tui_input::Input::default();
        step(&mut app, key(KeyCode::F(1)));
        paste(&mut app, "x");
        assert_eq!(app.url_input.value(), "");
    }

    #[test]
    fn copy_needs_a_response() {
        let mut app = app();
        assert!(step(&mut app, ctrl('k')).is_empty());
        assert_eq!(status(&app), "No response to copy.");
    }

    #[test]
    fn copy_pretty_prints_json_and_keeps_other_text() {
        for (body, want) in [("{\"a\":1}", "{\n  \"a\": 1\n}"), ("plain", "plain")] {
            let mut app = app();
            app.active_response = Some(response(body, &[]));
            let effect = only(step(&mut app, ctrl('k')));
            assert_report(&effect, "Response body copied to clipboard!", "Copy failed");
            let Io::CopyToClipboard(text) = effect.io else {
                panic!("expected CopyToClipboard");
            };
            assert_eq!(text, want);
        }
    }

    #[test]
    fn tab_cycles_focus_and_closes_zoom() {
        let mut app = app();
        app.zoom_editor_open = true;
        let mut seen = vec![];
        for _ in 0..6 {
            step(&mut app, key(KeyCode::Tab));
            seen.push(format!("{:?}", app.focus));
            assert!(!app.zoom_editor_open);
        }
        assert_eq!(
            seen,
            [
                "UrlBar",
                "ParamsEditor",
                "HeadersEditor",
                "BodyEditor",
                "Response",
                "Sidebar"
            ]
        );
    }

    #[test]
    fn t_in_the_response_pane_switches_to_the_tree_and_reports_it() {
        let mut app = app();
        app.focus = Focus::Response;

        step(&mut app, ch('t'));
        assert_eq!(status(&app), "❗ No response to show as a tree.");

        app.active_response = Some(response("<html>", &[]));
        step(&mut app, ch('t'));
        assert_eq!(status(&app), "❗ Not JSON: the response stays as raw text.");

        app.active_response = Some(response(r#"{"a":1}"#, &[]));
        step(&mut app, ch('t'));
        assert_eq!(
            status(&app),
            "🌳 Tree view: j/k move, Enter folds, t for raw text"
        );
        step(&mut app, ch('t'));
        assert_eq!(status(&app), "📄 Raw text view");
    }

    #[test]
    fn response_pane_keys_move_fold_and_leave() {
        let mut app = app();
        app.focus = Focus::Response;
        // Raw text: j/k scroll by a row.
        step(&mut app, ch('j'));
        step(&mut app, key(KeyCode::Down));
        assert_eq!(app.response_viewer.scroll, 2);
        step(&mut app, key(KeyCode::Up));
        step(&mut app, ch('k'));
        assert_eq!(app.response_viewer.scroll, 0);
        // A key the pane does not use changes nothing.
        assert!(step(&mut app, ch('x')).is_empty());
        assert!(app.focus == Focus::Response);
        assert!(!app.response_viewer.is_filtering());
        step(&mut app, key(KeyCode::Esc));
        assert!(app.focus == Focus::Sidebar);
    }

    /// The response pane's body as drawn, one string per row.
    fn response_pane(app: &mut App) -> Vec<String> {
        use ratatui::{Terminal, backend::TestBackend};
        let mut terminal = Terminal::new(TestBackend::new(40, 10)).unwrap();
        let response = app.active_response.clone();
        terminal
            .draw(|f| {
                app.response_viewer
                    .render(f, f.area(), false, response.as_ref(), true)
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        (0..10)
            .map(|y| (0..40).map(|x| buffer[(x, y)].symbol()).collect())
            .collect()
    }

    #[test]
    fn enter_and_space_fold_the_selected_tree_line() {
        let mut app = app();
        app.focus = Focus::Response;
        app.active_response = Some(response(r#"{"a":1}"#, &[]));
        step(&mut app, ch('t'));
        response_pane(&mut app);

        for (k, folded) in [(key(KeyCode::Enter), true), (ch(' '), false)] {
            assert!(step(&mut app, k).is_empty());
            let rows = response_pane(&mut app);
            let root = rows.iter().any(|r| r.contains("{… 1 key}"));
            assert_eq!(root, folded, "{rows:#?}");
        }
    }

    #[test]
    fn slash_opens_a_filter_line_that_takes_the_keys_until_enter() {
        let mut app = app();
        app.focus = Focus::Response;
        app.active_response = Some(response(r#"{"a":[1,2],"t":3}"#, &[]));

        step(&mut app, ch('/'));
        // `t`, `j` and Backspace edit the line instead of switching or scrolling.
        type_text(&mut app, "$.tj");
        assert!(step(&mut app, key(KeyCode::Backspace)).is_empty());
        assert_eq!(app.response_viewer.filter_line().unwrap().value(), "$.t");
        assert_eq!(app.response_viewer.scroll, 0);
        // Shortcuts wait too: Tab does not move focus away from an open line.
        step(&mut app, key(KeyCode::Tab));
        assert!(app.focus == Focus::Response);
        assert_eq!(status(&app), "");

        assert!(step(&mut app, key(KeyCode::Enter)).is_empty());
        assert_eq!(status(&app), "🔎 Filter on: $.t");
        assert!(app.response_viewer.filter_line().is_none());
        let rows = response_pane(&mut app);
        assert!(rows[0].contains("[$.t: 1 match]"), "{rows:#?}");

        // With the line closed, keys work the pane again.
        step(&mut app, key(KeyCode::Esc));
        assert!(app.focus == Focus::Sidebar);
    }

    #[test]
    fn an_invalid_filter_says_why_and_keeps_the_line_open() {
        let mut app = app();
        app.focus = Focus::Response;
        step(&mut app, ch('/'));
        type_text(&mut app, "$.a[");

        step(&mut app, key(KeyCode::Enter));
        assert!(
            status(&app).starts_with(r#"❗ JSONPath "$.a[": "#),
            "{}",
            status(&app)
        );
        assert_eq!(app.response_viewer.filter_line().unwrap().value(), "$.a[");
        assert!(app.focus == Focus::Response);
    }

    #[test]
    fn esc_on_the_filter_line_clears_an_emptied_filter_and_keeps_a_typed_one() {
        let mut app = app();
        app.focus = Focus::Response;
        step(&mut app, ch('/'));
        type_text(&mut app, "$.a");
        step(&mut app, key(KeyCode::Enter));

        // Esc with text: the line closes, the filter and status stay.
        step(&mut app, ch('/'));
        type_text(&mut app, "x");
        step(&mut app, key(KeyCode::Esc));
        assert!(app.response_viewer.filter_line().is_none());
        assert!(app.focus == Focus::Response);
        assert_eq!(status(&app), "🔎 Filter on: $.a");

        // Esc on an emptied line clears the filter.
        step(&mut app, ch('/'));
        for _ in 0.."$.a".len() {
            step(&mut app, key(KeyCode::Backspace));
        }
        step(&mut app, key(KeyCode::Esc));
        assert_eq!(status(&app), "Filter cleared");
    }

    fn paste_text(app: &mut App, text: &str) -> Vec<Effect> {
        handle(app, UserInput::Paste(text.to_string()))
    }

    #[test]
    fn a_multi_line_curl_pasted_into_import_arrives_whole_and_triggers_nothing() {
        let mut app = app();
        step(&mut app, ctrl('o'));
        // Terminals send a pasted newline as \r; as a key, \r would be Enter.
        let curl = "curl -X POST https://api.test/items \\\r  -H 'X: 1' \\\r\n  -d '{\"a\":1}'";

        assert!(paste_text(&mut app, curl).is_empty());
        assert!(app.import_popup_open);
        assert_eq!(
            app.import_input.lines(),
            [
                "curl -X POST https://api.test/items \\",
                "  -H 'X: 1' \\",
                "  -d '{\"a\":1}'"
            ]
        );
        assert_eq!(status(&app), "");
    }

    #[test]
    fn a_paste_into_an_editor_is_text_in_any_vim_mode() {
        for mode in [Mode::Normal, Mode::Insert] {
            let mut app = app();
            step(&mut app, key(KeyCode::F(4)));
            app.focus = Focus::BodyEditor;
            app.body_input = tui_textarea::TextArea::default();
            if mode == Mode::Insert {
                step(&mut app, ch('i'));
            }

            // In Normal mode, typed, `dd` would delete a line and `x` a character.
            paste_text(&mut app, "dd\nx");
            assert_eq!(app.body_input.lines(), ["dd", "x"], "{mode:?}");
            assert_eq!(app.vim.mode(), mode);
            assert!(app.focus == Focus::BodyEditor);
        }
    }

    #[test]
    fn a_paste_goes_to_the_field_that_takes_typing() {
        /// A field: its name, how to open it empty, and how to read it back.
        type Case = (&'static str, fn(&mut App), fn(&mut App) -> String);
        let cases: [Case; 8] = [
            (
                "params",
                |app| {
                    app.focus = Focus::ParamsEditor;
                    app.params_input = tui_textarea::TextArea::default();
                },
                |app| app.params_input.lines().join("|"),
            ),
            (
                "headers",
                |app| {
                    app.focus = Focus::HeadersEditor;
                    app.headers_input = tui_textarea::TextArea::default();
                },
                |app| app.headers_input.lines().join("|"),
            ),
            (
                "cookie jar",
                |app| {
                    open_cookies(app);
                    app.cookie_input = tui_textarea::TextArea::default();
                },
                |app| app.cookie_input.lines().join("|"),
            ),
            (
                "variables",
                |app| {
                    app.env_var_popup_open = true;
                    app.env_var_input = tui_textarea::TextArea::default();
                },
                |app| app.env_var_input.lines().join("|"),
            ),
            (
                "URL",
                |app| {
                    app.focus = Focus::UrlBar;
                    app.url_input = tui_input::Input::default();
                },
                |app| app.url_input.value().to_string(),
            ),
            (
                "rename",
                |app| {
                    open_rename(app);
                    app.rename_input = tui_input::Input::default();
                },
                |app| app.rename_input.value().to_string(),
            ),
            ("new environment", open_new_env_popup, |app| {
                app.new_env_input.value().to_string()
            }),
            (
                "filter",
                |app| {
                    app.focus = Focus::Response;
                    app.response_viewer.open_filter_line();
                },
                |app| {
                    app.response_viewer
                        .filter_line()
                        .unwrap()
                        .value()
                        .to_string()
                },
            ),
        ];
        for (name, open, read) in cases {
            let mut app = app();
            open(&mut app);
            assert!(paste_text(&mut app, "a\r\nb").is_empty(), "{name}");
            let want = match read(&mut app).contains('|') {
                true => "a|b",
                false => "a b",
            };
            assert_eq!(read(&mut app), want, "{name}");
            assert_eq!(status(&app), "", "{name}");
        }
    }

    #[test]
    fn a_one_line_field_drops_line_breaks_at_the_ends_and_keeps_its_cursor() {
        let mut app = app();
        app.focus = Focus::UrlBar;
        app.url_input = tui_input::Input::default().with_value("https://".into());
        paste_text(&mut app, "\napi.test/items\n");
        assert_eq!(app.url_input.value(), "https://api.test/items");
        assert_eq!(app.url_input.cursor(), "https://api.test/items".len());
    }

    #[test]
    fn a_paste_where_nothing_takes_text_runs_no_keys() {
        let mut app = super::tests::app();
        // As keys in the sidebar, `n` would do nothing but `q` would quit.
        paste_text(&mut app, "q");
        assert!(!matches!(app.current_screen, CurrentScreen::Exiting));
        assert_eq!(status(&app), "❗ Nothing here takes pasted text.");

        let mut app = super::tests::app();
        app.focus = Focus::Response;
        paste_text(&mut app, "t");
        assert_eq!(status(&app), "❗ Nothing here takes pasted text.");

        let mut app = super::tests::app();
        step(&mut app, ctrl('e'));
        paste_text(&mut app, "n");
        assert!(app.env_popup_open && !app.new_env_popup_open);
        assert_eq!(status(&app), "❗ Nothing here takes pasted text.");
    }

    #[test]
    fn a_key_still_goes_through_step() {
        let mut app = app();
        handle(&mut app, UserInput::Key(ch('q')));
        assert!(matches!(app.current_screen, CurrentScreen::Exiting));
    }

    proptest! {
        /// Every line break comes out as `\n`, and the text between them is kept. (A `\r`
        /// right before a `\n` is one break, so the parts between breaks are not empty.)
        #[test]
        fn line_breaks_become_newlines(
            parts in prop::collection::vec("[a-z ]{1,5}", 1..5),
            breaks in prop::collection::vec(prop_oneof![Just("\n"), Just("\r"), Just("\r\n")], 4),
        ) {
            let text: String = parts
                .iter()
                .zip(breaks.iter().cycle())
                .map(|(part, line_break)| format!("{part}{line_break}"))
                .collect();
            let unix = unix_line_breaks(&text);
            prop_assert!(!unix.contains('\r'));
            let want: String = parts.iter().map(|part| format!("{part}\n")).collect();
            prop_assert_eq!(unix, want);
        }

        /// One line has no line break, and only line breaks became spaces or went.
        #[test]
        fn one_line_has_no_line_breaks(text in "[a-z \n]{0,20}") {
            let line = one_line(&text);
            prop_assert!(!line.contains('\n'));
            prop_assert_eq!(line.replace(' ', ""), text.replace([' ', '\n'], ""));
        }
    }

    #[test]
    fn ctrl_s_saves_editor_text_into_selected_request() {
        let mut app = app();
        app.url_input = tui_input::Input::default().with_value("http://new".into());
        app.headers_input = tui_textarea::TextArea::new(vec!["X: 1".into()]);
        app.body_input = tui_textarea::TextArea::new(vec!["a".into(), "b".into()]);

        let effect = only(step(&mut app, ctrl('s')));
        assert!(matches!(effect.io, Io::SaveCollection));
        assert_report(&effect, "💾 Collection saved!", "❌ Failed to save");
        let saved = tree_request(&app, "r1");
        assert_eq!(saved.url, "http://new");
        assert_eq!(saved.headers, HashMap::from([("X".into(), "1".into())]));
        assert_eq!(saved.body.content.as_deref(), Some("a\nb"));
    }

    #[test]
    fn ctrl_s_does_nothing_on_folders_or_empty_tree() {
        let mut app = app();
        app.selected_node_idx = 1;
        assert!(step(&mut app, ctrl('s')).is_empty());
        assert!(step(&mut empty_app(), ctrl('s')).is_empty());
    }

    #[test]
    fn ctrl_n_and_ctrl_f_create_and_then_select_items() {
        for (k, ok, rows_after) in [
            (ctrl('n'), "✨ New request created!", 3),
            (ctrl('f'), "📁 New folder created!", 3),
        ] {
            let mut app = app();
            let effect = only(step(&mut app, k));
            assert!(matches!(effect.io, Io::SaveCollection));
            let Then::SelectCreated { ok: got_ok, .. } = &effect.then else {
                panic!("expected SelectCreated");
            };
            assert_eq!(*got_ok, ok);
            after(&mut app, effect.then, Ok(Output::Nothing));
            assert_eq!(app.get_visible_nodes().len(), rows_after);
            assert_eq!(
                app.selected_node_idx, 1,
                "new item goes right after the selection"
            );
        }
    }

    #[test]
    fn ctrl_y_cycles_methods_and_fixes_body_type() {
        let mut app = app();
        let mut seen = vec![];
        for _ in 0..9 {
            let effect = only(step(&mut app, ctrl('y')));
            after(&mut app, effect.then, Ok(Output::Nothing));
            let r = tree_request(&app, "r1");
            seen.push(format!("{:?}/{:?}", r.method, r.body.body_type));
        }
        assert_eq!(
            seen,
            [
                "POST/RawJson",
                "PUT/RawJson",
                "DELETE/None",
                "PATCH/RawJson",
                "OPTIONS/None",
                "HEAD/None",
                "GRAPHQL/RawText",
                "WEBSOCKET/RawText",
                "GET/None"
            ]
        );
        assert_eq!(status(&app), "🔄 Method changed to GET");
    }

    /// Every method, so a method added to the model must be added here, and then fails
    /// `the_method_cycle_holds_every_method_once` until it joins the cycle too.
    fn every_method() -> Vec<HttpMethod> {
        use HttpMethod::*;
        let all = vec![
            GET, POST, PUT, DELETE, PATCH, OPTIONS, HEAD, GRAPHQL, WEBSOCKET,
        ];
        for m in &all {
            // Not run for its value: the match stops compiling when a variant is added.
            match m {
                GET | POST | PUT | DELETE | PATCH | OPTIONS | HEAD | GRAPHQL | WEBSOCKET => {}
                // Not in the cycle: a run block has no method to change.
                RUN => {}
            }
        }
        all
    }

    #[test]
    fn the_method_cycle_holds_every_method_once() {
        for method in every_method() {
            let count = METHOD_CYCLE.iter().filter(|m| **m == method).count();
            assert_eq!(count, 1, "{method:?}");
        }
        assert_eq!(METHOD_CYCLE.len(), every_method().len());
    }

    #[test]
    fn a_full_cycle_visits_every_method_and_returns_to_the_start() {
        for start in every_method() {
            let mut visited = vec![start.clone()];
            for _ in 0..METHOD_CYCLE.len() {
                visited.push(next_method(visited.last().unwrap()));
            }
            assert_eq!(visited.last(), Some(&start), "from {start:?}");
            for method in every_method() {
                assert!(visited.contains(&method), "{method:?} from {start:?}");
            }
        }
    }

    #[test]
    fn method_and_body_type_rules() {
        assert!(next_method(&HttpMethod::PATCH) == HttpMethod::OPTIONS);
        assert!(next_method(&HttpMethod::OPTIONS) == HttpMethod::HEAD);
        assert!(next_method(&HttpMethod::HEAD) == HttpMethod::GRAPHQL);
        assert!(next_method(&HttpMethod::GRAPHQL) == HttpMethod::WEBSOCKET);
        assert!(next_method(&HttpMethod::WEBSOCKET) == HttpMethod::GET);
        assert!(body_type_for(&HttpMethod::WEBSOCKET, BodyType::None) == BodyType::RawText);
        assert!(body_type_for(&HttpMethod::WEBSOCKET, BodyType::RawJson) == BodyType::RawJson);
        assert!(body_type_for(&HttpMethod::GRAPHQL, BodyType::None) == BodyType::RawText);
        assert!(body_type_for(&HttpMethod::GRAPHQL, BodyType::RawJson) == BodyType::RawJson);
        assert!(body_type_for(&HttpMethod::POST, BodyType::FormData) == BodyType::FormData);
        assert!(body_type_for(&HttpMethod::HEAD, BodyType::RawText) == BodyType::None);
    }

    #[test]
    fn ctrl_b_cycles_body_types() {
        let mut app = app();
        let mut seen = vec![];
        for _ in 0..4 {
            let effect = only(step(&mut app, ctrl('b')));
            after(&mut app, effect.then, Ok(Output::Nothing));
            seen.push(format!("{:?}", tree_request(&app, "r1").body.body_type));
        }
        assert_eq!(seen, ["RawJson", "RawText", "FormData", "None"]);
        assert_eq!(status(&app), "🔄 Body type changed to None");
    }

    #[test]
    fn method_and_body_shortcuts_refuse_folders_and_ignore_empty_tree() {
        let mut app = app();
        app.selected_node_idx = 1;
        assert!(step(&mut app, ctrl('y')).is_empty());
        assert_eq!(status(&app), "❗ Cannot change HTTP method of a folder.");
        assert!(step(&mut app, ctrl('b')).is_empty());
        assert_eq!(status(&app), "❗ Cannot change body type of a folder.");

        let mut empty = empty_app();
        assert!(step(&mut empty, ctrl('y')).is_empty());
        assert_eq!(empty.status_message, None);
    }

    #[test]
    fn f2_zooms_only_editors() {
        let mut app = app();
        step(&mut app, key(KeyCode::F(2)));
        assert!(!app.zoom_editor_open);
        assert_eq!(
            status(&app),
            "❗ You can only zoom the Params, Headers or Body editors."
        );
        for focus in [Focus::ParamsEditor, Focus::HeadersEditor, Focus::BodyEditor] {
            app.focus = focus;
            step(&mut app, key(KeyCode::F(2)));
            assert!(app.zoom_editor_open);
            step(&mut app, key(KeyCode::F(2)));
            assert!(!app.zoom_editor_open);
        }
    }

    #[test]
    fn f3_formats_body_json() {
        let mut app = app();
        step(&mut app, key(KeyCode::F(3)));
        assert_eq!(
            status(&app),
            "❗ You must be in the Body Editor to format JSON."
        );

        app.focus = Focus::BodyEditor;
        app.body_input = tui_textarea::TextArea::new(vec!["{\"a\":".into(), "1}".into()]);
        step(&mut app, key(KeyCode::F(3)));
        assert_eq!(app.body_input.lines(), ["{", "  \"a\": 1", "}"]);
        assert_eq!(status(&app), "✨ JSON perfectly formatted!");

        app.body_input = tui_textarea::TextArea::new(vec!["{nope".into()]);
        step(&mut app, key(KeyCode::F(3)));
        assert_eq!(app.body_input.lines(), ["{nope"]);
        assert_eq!(status(&app), "❌ Invalid JSON! Cannot format.");
    }

    #[test]
    fn a_vim_yank_or_delete_is_copied_to_the_clipboard() {
        let mut app = app();
        app.focus = Focus::BodyEditor;
        app.body_input = tui_textarea::TextArea::from(["one", "two"]);
        step(&mut app, key(KeyCode::F(4)));
        assert!(step(&mut app, ch('y')).is_empty(), "y waits for its motion");
        let effect = only(step(&mut app, ch('y')));
        assert!(matches!(&effect.io, Io::CopyToClipboard(text) if text == "one"));
        assert!(matches!(effect.then, Then::WarnClipboardOnce));
        step(&mut app, ch('d'));
        let effect = only(step(&mut app, ch('d')));
        assert!(matches!(&effect.io, Io::CopyToClipboard(text) if text == "one"));
        step(&mut app, ch('p'));
        assert_eq!(app.body_input.lines(), ["two", "one"]);
        assert!(
            step(&mut app, ch('j')).is_empty(),
            "a motion copies nothing"
        );
    }

    #[test]
    fn a_clipboard_out_of_reach_is_reported_once() {
        let mut app = app();
        after(&mut app, Then::WarnClipboardOnce, Ok(Output::Nothing));
        assert_eq!(status(&app), "", "a copy that worked says nothing");
        after(&mut app, Then::WarnClipboardOnce, Err("no display".into()));
        assert_eq!(
            status(&app),
            "❗ Vim's p still pastes what you yank, but the system clipboard is out of reach: no display"
        );
        app.status_message = None;
        after(&mut app, Then::WarnClipboardOnce, Err("no display".into()));
        assert_eq!(status(&app), "", "only once");
    }

    #[test]
    fn another_editor_starts_vim_afresh_and_takes_the_old_selection_down() {
        let mut app = app();
        app.focus = Focus::HeadersEditor;
        app.headers_input = tui_textarea::TextArea::from(["A: 1"]);
        step(&mut app, key(KeyCode::F(4)));
        step(&mut app, ch('v'));
        step(&mut app, ch('l'));
        assert_eq!(app.vim.mode(), Mode::Visual);
        assert!(app.headers_input.selection_range().is_some());

        app.focus = Focus::BodyEditor; // as Tab would
        app.body_input = tui_textarea::TextArea::from(["ab"]);
        step(&mut app, ch('l'));
        assert_eq!(app.vim.mode(), Mode::Normal);
        assert_eq!(app.headers_input.selection_range(), None);
        assert_eq!(app.body_input.selection_range(), None, "l only moved");

        step(&mut app, ch('v'));
        step(&mut app, key(KeyCode::F(4)));
        assert_eq!(
            app.body_input.selection_range(),
            None,
            "F4 takes it down too"
        );
        assert_eq!(app.vim.mode(), Mode::Normal);
    }

    #[test]
    fn text_from_the_external_editor_ends_vims_selection() {
        let mut app = app();
        app.focus = Focus::HeadersEditor;
        app.headers_input = tui_textarea::TextArea::from(["A: 1", "B: 2", "C: 3"]);
        step(&mut app, key(KeyCode::F(4)));
        for c in "GV".chars() {
            step(&mut app, ch(c));
        }
        f6(&mut app, Focus::HeadersEditor);
        after(
            &mut app,
            Then::ReplaceText(TextBox::Headers),
            Ok(Output::Text("A: 1".into())),
        );
        step(&mut app, ch('d'));
        assert_eq!(app.vim.mode(), Mode::Normal);
        assert_eq!(app.headers_input.lines(), ["A: 1"], "d waits for a motion");
    }

    #[test]
    fn a_vim_search_that_finds_nothing_says_so_in_the_status_line() {
        let mut app = app();
        app.focus = Focus::BodyEditor;
        app.body_input = tui_textarea::TextArea::from(["one"]);
        step(&mut app, key(KeyCode::F(4)));
        type_text(&mut app, "/zz");
        assert!(step(&mut app, key(KeyCode::Enter)).is_empty());
        assert_eq!(status(&app), "❗ Not found: zz");
        assert!(app.focus == Focus::BodyEditor);
    }

    #[test]
    fn f4_toggles_vim_and_resets_mode() {
        let mut app = app();
        app.focus = Focus::HeadersEditor;
        step(&mut app, key(KeyCode::F(4)));
        step(&mut app, ch('i'));
        assert_eq!(app.vim.mode(), Mode::Insert);
        step(&mut app, key(KeyCode::F(4)));
        step(&mut app, key(KeyCode::F(4)));
        assert!(app.vim_emulation_active && app.vim.mode() == Mode::Normal);
        assert_eq!(status(&app), "🟢 Vim Mode Enabled");
        step(&mut app, key(KeyCode::F(4)));
        assert!(!app.vim_emulation_active);
        assert_eq!(status(&app), "🔴 Vim Mode Disabled");
    }

    // --- Sidebar ---

    #[test]
    fn sidebar_moves_within_rows_and_syncs_editors() {
        let mut app = app();
        step(&mut app, ch('k'));
        assert_eq!(app.selected_node_idx, 0);
        step(&mut app, key(KeyCode::Down));
        assert_eq!(app.selected_node_idx, 1);
        assert_eq!(app.url_input.value(), "", "folders clear the editors");
        step(&mut app, ch('k'));
        assert_eq!(app.selected_node_idx, 0);
        step(&mut app, ch('j'));
        assert_eq!(app.selected_node_idx, 1);
        step(&mut app, ch('j'));
        assert_eq!(app.selected_node_idx, 1, "no row below");
        step(&mut app, key(KeyCode::Up));
        assert_eq!(
            (app.selected_node_idx, app.url_input.value()),
            (0, "http://h/r1")
        );
        step(&mut app, ch('x')); // unmapped
        assert_eq!(app.selected_node_idx, 0);
    }

    #[test]
    fn sidebar_enter_toggles_folders() {
        let mut app = app();
        app.selected_node_idx = 1;
        assert!(step(&mut app, key(KeyCode::Enter)).is_empty());
        assert_eq!(app.get_visible_nodes().len(), 3);
        assert!(step(&mut app, key(KeyCode::Enter)).is_empty());
        assert_eq!(app.get_visible_nodes().len(), 2);
        assert!(step(&mut empty_app(), key(KeyCode::Enter)).is_empty());
    }

    #[test]
    fn the_keymap_knows_every_place_that_types_text() {
        let typing: Vec<Context> = TYPING.iter().map(|(context, _)| *context).collect();
        let shared = [Context::Always, Context::Panes];
        let listed: Vec<Context> = keymap::TYPES_TEXT
            .iter()
            .copied()
            .filter(|context| !shared.contains(context))
            .collect();
        assert_eq!(typing, listed);
    }

    #[test]
    fn ctrl_enter_and_f5_send_the_unsaved_edits_from_every_pane() {
        let ctrl_enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL);
        let focuses: [fn() -> Focus; 5] = [
            || Focus::Sidebar,
            || Focus::UrlBar,
            || Focus::HeadersEditor,
            || Focus::BodyEditor,
            || Focus::Response,
        ];
        for send in [ctrl_enter, key(KeyCode::F(5))] {
            for focus in focuses {
                let mut app = app();
                app.url_input = tui_input::Input::default().with_value("https://x.test/new".into());
                app.body_input = tui_textarea::TextArea::new(vec!["unsaved".into()]);
                app.focus = focus();
                let focus = format!("{:?}", app.focus);
                let Io::SendRequest(req, _) = only(step(&mut app, send)).io else {
                    panic!("expected SendRequest from {focus}");
                };
                assert_eq!(req.url, "https://x.test/new", "from {focus}");
                assert_eq!(req.body.content.as_deref(), Some("unsaved"), "from {focus}");
                assert_eq!(format!("{:?}", app.focus), focus, "sending keeps the focus");
            }
        }
    }

    #[test]
    fn sending_with_a_folder_selected_says_to_select_a_request() {
        let mut app = app();
        step(&mut app, key(KeyCode::Down));
        assert!(step(&mut app, key(KeyCode::F(5))).is_empty());
        assert_eq!(status(&app), "❗ Select a request to send it.");
    }

    #[test]
    fn a_popup_keeps_the_send_keys_to_itself() {
        let mut app = app();
        app.rename_popup_open = true;
        assert!(step(&mut app, key(KeyCode::F(5))).is_empty());
    }

    #[test]
    fn a_send_fills_in_place_variables_ahead_of_the_globals() {
        let mut app = app();
        if let CollectionItem::Request(r1) = &mut app.root_collection.items[0] {
            r1.in_place = vec![
                ("host".into(), "http://file".into()),
                ("who".into(), "file".into()),
            ];
        }
        app.globals.insert("who".into(), "global".into());
        app.url_input = tui_input::Input::default().with_value("{{host}}/{{who}}/{{env}}".into());
        let Io::SendRequest(req, _) = only(step(&mut app, key(KeyCode::F(5)))).io else {
            panic!("expected SendRequest");
        };
        assert_eq!(crate::sent_url::sent(&req.url), "http://file/file/{{env}}");
    }

    #[test]
    fn sidebar_enter_sends_request_with_editors_cookies_and_env() {
        let mut app = app();
        app.url_input = tui_input::Input::default().with_value("{{base}}/z".into());
        let effect = only(step(&mut app, key(KeyCode::Enter)));
        let Io::SendRequest(req, env) = effect.io else {
            panic!("expected SendRequest");
        };
        assert_eq!(req.url, "{{base}}/z");
        assert!(!req.headers.contains_key("Cookie"));
        assert!(env.is_none());

        app.cookie_jar = jar(&["localhost sid=1"]);
        app.active_env_idx = Some(1);
        let Io::SendRequest(req, env) = only(step(&mut app, key(KeyCode::Enter))).io else {
            panic!("expected SendRequest");
        };
        assert!(
            !req.headers.contains_key("Cookie"),
            "the engine adds jar cookies once the URL is resolved"
        );
        assert_eq!(env.unwrap().name, "Prod");
    }

    #[test]
    fn a_requests_cookie_spellings_fold_into_one_sorted_header() {
        let headers = HashMap::from([
            ("cookie".into(), "sid=mine; flag".into()),
            ("COOKIE".into(), "b=2".into()),
            ("Accept".into(), "*/*".into()),
        ]);

        let sent = with_one_cookie_header(headers);

        assert_eq!(
            sent,
            HashMap::from([
                ("Cookie".into(), "b=2; flag; sid=mine".into()),
                ("Accept".into(), "*/*".into()),
            ])
        );
    }

    #[test]
    fn without_any_cookies_the_headers_are_unchanged() {
        let headers = HashMap::from([("Accept".into(), "*/*".into())]);
        assert_eq!(with_one_cookie_header(headers.clone()), headers);
    }

    fn cookie_map() -> impl Strategy<Value = HashMap<String, String>> {
        prop::collection::hash_map("[a-d]", "[0-9]{1,2}", 0..4)
    }

    proptest! {
        /// Whatever spellings of `Cookie` the request uses: exactly one cookie header is
        /// sent; it holds every cookie of the request, by name; and other headers are
        /// untouched.
        #[test]
        fn a_requests_cookies_fold_into_one_cookie_header(
            own in prop::collection::vec(
                (prop::sample::select(vec!["Cookie", "cookie", "COOKIE"]), cookie_map()),
                0..3,
            ),
        ) {
            let mut headers = HashMap::from([("Accept".to_string(), "*/*".to_string())]);
            let mut expected: BTreeMap<String, String> = BTreeMap::new();
            let mut by_spelling: BTreeMap<&str, HashMap<String, String>> = BTreeMap::new();
            for (spelling, cookies) in own {
                by_spelling.entry(spelling).or_default().extend(cookies);
            }
            for (spelling, cookies) in &by_spelling {
                let mut pairs: Vec<_> = cookies.iter().map(|(k, v)| format!("{k}={v}")).collect();
                pairs.sort();
                headers.insert(spelling.to_string(), pairs.join("; "));
                expected.extend(cookies.clone());
            }

            let sent = with_one_cookie_header(headers);

            let cookie_headers: Vec<_> = sent
                .keys()
                .filter(|k| k.eq_ignore_ascii_case("cookie"))
                .collect();
            prop_assert_eq!(cookie_headers.len(), usize::from(!expected.is_empty()));
            prop_assert_eq!(sent.get("Accept").map(String::as_str), Some("*/*"));
            let got: BTreeMap<String, String> = sent
                .get("Cookie")
                .map(|h| {
                    h.split("; ")
                        .filter_map(|p| p.split_once('='))
                        .map(|(k, v)| (k.to_string(), v.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            prop_assert_eq!(got, expected);
        }
    }

    #[test]
    fn delete_asks_first_and_y_or_enter_deletes_and_names_what_went() {
        for (ask, confirm) in [
            (key(KeyCode::Delete), ch('y')),
            (key(KeyCode::Delete), ch('Y')),
            (key(KeyCode::Backspace), key(KeyCode::Enter)),
        ] {
            let mut app = app();
            app.selected_node_idx = 1;
            assert!(step(&mut app, ask).is_empty());
            assert_eq!(
                app.get_visible_nodes().len(),
                2,
                "nothing goes before confirming"
            );
            assert_eq!(
                app.pending_delete,
                Some(PendingDelete {
                    id: "f1".into(),
                    what: "folder \"Folder\" and the 1 item in it".into()
                })
            );

            let effect = only(step(&mut app, confirm));
            assert_report(
                &effect,
                "🚮 Deleted folder \"Folder\" and the 1 item in it.",
                "❌ Failed to save after delete",
            );
            assert_eq!(app.get_visible_nodes().len(), 1);
            assert_eq!(app.selected_node_idx, 0);
            assert_eq!(app.pending_delete, None);
        }
        let mut empty = empty_app();
        assert!(step(&mut empty, key(KeyCode::Delete)).is_empty());
        assert_eq!(empty.pending_delete, None);
    }

    #[test]
    fn n_or_esc_keeps_the_node_and_other_keys_wait() {
        for keep in [ch('n'), ch('N'), key(KeyCode::Esc)] {
            let mut app = app();
            step(&mut app, key(KeyCode::Backspace));

            // A second Backspace, or any other key, neither deletes nor answers.
            for other in [
                key(KeyCode::Backspace),
                key(KeyCode::Delete),
                ch('q'),
                ch('j'),
            ] {
                assert!(step(&mut app, other).is_empty());
            }
            assert!(app.pending_delete.is_some());
            assert!(!matches!(app.current_screen, CurrentScreen::Exiting));
            assert_eq!(app.selected_node_idx, 0);

            assert!(step(&mut app, keep).is_empty());
            assert_eq!(app.pending_delete, None);
            assert_eq!(app.get_visible_nodes().len(), 2);
            assert_eq!(status(&app), "Kept request \"One\".");
        }
    }

    #[test]
    fn a_confirm_key_with_nothing_pending_does_nothing() {
        let mut app = app();
        assert!(run(&mut app, Action::Delete).is_empty());
        assert!(run(&mut app, Action::KeepNode).is_empty());
        assert_eq!(app.get_visible_nodes().len(), 2);
        assert_eq!(status(&app), "");
    }

    #[test]
    fn a_node_is_described_by_kind_name_and_what_is_inside() {
        let node = |node_type| VisibleNode {
            id: "x".into(),
            name: "Users".into(),
            depth: 0,
            node_type,
        };
        let folder = || node(NodeType::Folder { expanded: false });
        let req = node(NodeType::Request(Box::new(request(
            "x",
            "Users",
            HttpMethod::GET,
            BodyType::None,
        ))));
        assert_eq!(describe_node(&req, 0), "request \"Users\"");
        assert_eq!(describe_node(&folder(), 0), "empty folder \"Users\"");
        assert_eq!(
            describe_node(&folder(), 1),
            "folder \"Users\" and the 1 item in it"
        );
        assert_eq!(
            describe_node(&folder(), 3),
            "folder \"Users\" and the 3 items in it"
        );
    }

    #[test]
    fn a_header_line_that_cannot_be_read_stops_sending_and_saving() {
        let mut app = app();
        let before = tree_request(&app, "r1");
        app.headers_input = tui_textarea::TextArea::new(vec!["Authorization Bearer x".into()]);
        let why = "header line \"Authorization Bearer x\" needs a name, then ':'";

        assert!(step(&mut app, key(KeyCode::Enter)).is_empty());
        assert_eq!(status(&app), format!("❌ Not sent: {why}"));
        assert!(step(&mut app, ctrl('s')).is_empty());
        assert_eq!(status(&app), format!("❌ Not saved: {why}"));
        set_status(&mut app, "");
        assert!(step(&mut app, ctrl('b')).is_empty());
        assert_eq!(status(&app), format!("❌ Not saved: {why}"));
        app.focus = Focus::UrlBar;
        assert!(step(&mut app, key(KeyCode::Enter)).is_empty());
        assert_eq!(status(&app), format!("❌ Not updated: {why}"));
        let after = tree_request(&app, "r1");
        assert_eq!(
            (after.url, after.headers, after.body.body_type),
            (before.url, before.headers, before.body.body_type),
            "nothing changed in memory"
        );
    }

    #[test]
    fn sidebar_e_edits_url_and_q_quits() {
        let mut app = app();
        step(&mut app, ch('e'));
        assert!(app.focus == Focus::UrlBar);
        app.focus = Focus::Sidebar;
        step(&mut app, ch('q'));
        assert!(matches!(app.current_screen, CurrentScreen::Exiting));
    }

    // --- URL bar and editors ---

    #[test]
    fn url_bar_types_and_enter_commits_in_memory() {
        let mut app = app();
        app.focus = Focus::UrlBar;
        type_text(&mut app, "/more");
        assert_eq!(app.url_input.value(), "http://h/r1/more");
        assert!(step(&mut app, key(KeyCode::Enter)).is_empty());
        assert!(app.focus == Focus::Sidebar);
        assert_eq!(tree_request(&app, "r1").url, "http://h/r1/more");
        assert_eq!(status(&app), "📝 URL updated in memory. (Ctrl+S to save)");
    }

    #[test]
    fn url_bar_enter_on_folder_and_esc_just_leave() {
        let mut app = app();
        app.selected_node_idx = 1;
        app.focus = Focus::UrlBar;
        step(&mut app, key(KeyCode::Enter));
        assert!(app.focus == Focus::Sidebar);
        assert_eq!(app.status_message, None);

        app.focus = Focus::UrlBar;
        app.zoom_editor_open = true;
        step(&mut app, key(KeyCode::Esc));
        assert!(app.focus == Focus::Sidebar && !app.zoom_editor_open);
    }

    #[test]
    fn each_editor_types_into_itself_and_esc_leaves() {
        let mut app = app();
        app.headers_input = tui_textarea::TextArea::default();
        app.body_input = tui_textarea::TextArea::default();

        app.focus = Focus::HeadersEditor;
        type_text(&mut app, "X-Id: 7");
        app.focus = Focus::BodyEditor;
        type_text(&mut app, "hi");
        assert_eq!(app.headers_input.lines(), ["X-Id: 7"]);
        assert_eq!(app.body_input.lines(), ["hi"]);

        for focus in [Focus::HeadersEditor, Focus::BodyEditor] {
            app.focus = focus;
            app.zoom_editor_open = true;
            step(&mut app, key(KeyCode::Esc));
            assert!(app.focus == Focus::Sidebar && !app.zoom_editor_open);
        }
    }

    #[test]
    fn headers_typed_in_the_headers_editor_are_saved() {
        let mut app = app();
        app.headers_input = tui_textarea::TextArea::default();
        app.focus = Focus::HeadersEditor;
        type_text(&mut app, "X-Id: 7");
        only(step(&mut app, ctrl('s')));
        assert_eq!(
            tree_request(&app, "r1").headers,
            HashMap::from([("X-Id".into(), "7".into())])
        );
        assert_eq!(tree_request(&app, "r1").body.content.as_deref(), Some("{}"));
    }

    /// Types `text` the way the terminal delivers it, through [`handle`], which keeps the URL
    /// and the Params pane in step.
    fn handle_text(app: &mut App, text: &str) {
        for c in text.chars() {
            assert!(handle(app, UserInput::Key(ch(c))).is_empty());
        }
    }

    #[test]
    fn params_typed_in_the_params_pane_become_the_urls_query_and_are_saved() {
        let mut app = app();
        app.url_input = tui_input::Input::new("http://h/r1?old=1#top".into());
        app.params_input = tui_textarea::TextArea::default();
        app.focus = Focus::ParamsEditor;
        handle_text(&mut app, "q=a b");
        assert_eq!(app.url_input.value(), "http://h/r1?q=a%20b#top");
        handle(&mut app, UserInput::Key(key(KeyCode::Enter)));
        handle_text(&mut app, "tag={{t}}");
        handle(&mut app, UserInput::Paste("\ntag=2".into()));
        assert_eq!(
            app.url_input.value(),
            "http://h/r1?q=a%20b&tag={{t}}&tag=2#top"
        );
        only(step(&mut app, ctrl('s')));
        assert_eq!(
            tree_request(&app, "r1").url,
            "http://h/r1?q=a%20b&tag={{t}}&tag=2#top"
        );
    }

    #[test]
    fn a_url_typed_in_the_url_bar_shows_its_params() {
        let mut app = app();
        app.url_input = tui_input::Input::new("http://h?a=1".into());
        app.focus = Focus::UrlBar;
        handle_text(&mut app, "&b=x%20y");
        assert_eq!(app.params_input.lines(), ["a=1", "b=x y"]);
        handle(&mut app, UserInput::Paste("&c".into()));
        assert_eq!(app.params_input.lines(), ["a=1", "b=x y", "c"]);
    }

    #[test]
    fn selecting_a_request_shows_its_params() {
        let mut app = app();
        let mut req = tree_request(&app, "r1");
        req.url = "http://h?id=7&id=8".into();
        app.update_request_in_tree(&req);
        app.sync_ui_to_selected_node();
        assert_eq!(app.params_input.lines(), ["id=7", "id=8"]);
        app.selected_node_idx = 1;
        app.sync_ui_to_selected_node();
        assert_eq!(app.params_input.lines(), [""], "a folder has no params");
    }

    #[test]
    fn selecting_another_request_keeps_its_url_as_written() {
        let mut app = app();
        let mut req = tree_request(&app, "r1");
        req.url = "http://h?a=b+c".into();
        app.update_request_in_tree(&req);
        app.selected_node_idx = 1;
        app.sync_ui_to_selected_node();
        app.focus = Focus::Sidebar;
        handle(&mut app, UserInput::Key(key(KeyCode::Up)));
        assert_eq!(app.url_input.value(), "http://h?a=b+c");
        assert_eq!(app.params_input.lines(), ["a=b c"]);
    }

    #[test]
    fn moving_through_the_params_leaves_a_hand_typed_url_as_it_is() {
        let mut app = app();
        app.url_input = tui_input::Input::new("http://h?a=%41".into());
        app.params_input = tui_textarea::TextArea::new(query::lines("http://h?a=%41"));
        app.focus = Focus::ParamsEditor;
        handle(&mut app, UserInput::Key(key(KeyCode::Left)));
        assert_eq!(app.url_input.value(), "http://h?a=%41");
    }

    #[test]
    fn vim_keys_go_to_the_headers_editor_when_it_is_focused() {
        let mut app = app();
        app.headers_input = tui_textarea::TextArea::default();
        app.focus = Focus::HeadersEditor;
        step(&mut app, key(KeyCode::F(4)));
        type_text(&mut app, "iA: 1");
        assert_eq!(app.headers_input.lines(), ["A: 1"]);
        assert_eq!(app.body_input.lines(), ["{}"], "body untouched");
        assert_eq!(
            app.headers_input.cursor_style(),
            ratatui::style::Style::default().add_modifier(ratatui::style::Modifier::UNDERLINED)
        );
    }

    #[test]
    fn vim_normal_mode_absorbs_keys_and_esc_returns_to_normal_then_leaves() {
        let mut app = app();
        app.body_input = tui_textarea::TextArea::default();
        app.focus = Focus::BodyEditor;
        step(&mut app, key(KeyCode::F(4)));
        step(&mut app, ch('x')); // Normal mode: delete-char, not typing
        assert_eq!(app.body_input.lines(), [""]);
        type_text(&mut app, "ihi"); // 'i' enters Insert, then typing passes through
        assert_eq!(app.body_input.lines(), ["hi"]);

        // Esc in Insert mode returns to Normal mode and stays in the editor (#58).
        step(&mut app, key(KeyCode::Esc));
        assert!(app.vim.mode() == Mode::Normal);
        assert!(app.focus == Focus::BodyEditor);
        step(&mut app, ch('x')); // a Normal-mode command now works on the typed text
        assert_eq!(app.body_input.lines(), ["h"]);

        // Esc in Normal mode leaves the editor.
        step(&mut app, key(KeyCode::Esc));
        assert!(app.focus == Focus::Sidebar);
    }

    // --- Worker messages ---

    #[test]
    fn request_started_marks_loading_and_clears_shown_response() {
        let mut app = app();
        app.active_response = Some(response("old", &[]));
        app.response_viewer.scroll = 5;
        assert!(on_ui_message(&mut app, UiMessage::RequestStarted("r1".into())).is_empty());
        assert!(app.is_loading && app.active_response.is_none());
        assert_eq!(app.response_viewer.scroll, 0);

        assert!(on_ui_message(&mut app, UiMessage::RequestStarted("r2".into())).is_empty());
        assert!(app.loading_requests.contains("r1") && app.loading_requests.contains("r2"));
    }

    // --- Agents ---

    /// A file `a.http` with `login` and `me`, and `sub/b.http` with `list`, all folded.
    fn agent_app() -> App<'static> {
        let req = |id: &str, name: &str| {
            CollectionItem::Request(request(id, name, HttpMethod::GET, BodyType::None))
        };
        let folder = |id: &str, items| {
            CollectionItem::Folder(Folder {
                id: id.into(),
                name: id.into(),
                items,
            })
        };
        let root = Collection {
            id: "root".into(),
            name: "Root".into(),
            description: None,
            items: vec![
                folder(
                    "a.http",
                    vec![req("a.http#0", "login"), req("a.http#1", "me")],
                ),
                folder(
                    "sub/",
                    vec![folder("sub/b.http", vec![req("sub/b.http#0", "list")])],
                ),
            ],
        };
        let mut app = App::new(root, vec![]);
        app.status_message = None;
        app
    }

    fn at(file: &str, index: usize, name: &str) -> remote::Located {
        remote::Located {
            file: file.into(),
            index,
            name: name.into(),
        }
    }

    fn agent(app: &mut App, event: remote::Event) -> Vec<Effect> {
        on_ui_message(app, UiMessage::Agent(event))
    }

    /// The window's answer to showing `at` in `pane`.
    fn shown(app: &mut App, at: remote::Located, pane: Pane) -> Result<(), String> {
        let (reply, mut answer) = remote::Reply::channel();
        assert!(agent(app, remote::Event::Show(at, pane, reply)).is_empty());
        answer.try_recv().expect("answered at once")
    }

    #[test]
    fn an_agents_note_goes_to_the_status_bar_and_trouble_to_the_status_line() {
        let mut app = agent_app();
        let note = |note| remote::Event::Note(note);
        agent(&mut app, note(remote::Note::Connected));
        agent(&mut app, note(remote::Note::Asked("send a.http#me".into())));
        assert_eq!(app.agents.connected, 1);
        assert_eq!(app.agents.last.as_deref(), Some("send a.http#me"));
        assert!(app.status_message.is_none());
        agent(
            &mut app,
            note(remote::Note::Unavailable("address in use".into())),
        );
        assert_eq!(
            status(&app),
            "🤖 agents can't reach this window: address in use"
        );
    }

    #[test]
    fn showing_opens_the_folders_on_the_way_and_focuses_the_pane() {
        let mut app = agent_app();
        assert_eq!(
            shown(&mut app, at("sub/b.http", 0, "list"), Pane::Response),
            Ok(())
        );
        assert!(app.expanded_folders.contains("sub/"));
        assert!(app.expanded_folders.contains("sub/b.http"));
        assert_eq!(app.active_request_id.as_deref(), Some("sub/b.http#0"));
        assert_eq!(app.focus, Focus::Response);
        assert_eq!(
            shown(&mut app, at("a.http", 1, "me"), Pane::Request),
            Ok(())
        );
        assert_eq!(app.active_request_id.as_deref(), Some("a.http#1"));
        assert_eq!(app.focus, Focus::UrlBar);
        assert_eq!(
            shown(&mut app, at("a.http", 0, "login"), Pane::Sidebar),
            Ok(())
        );
        assert_eq!(selected_request(&app).unwrap().name, "login");
        assert_eq!(app.focus, Focus::Sidebar);
    }

    #[test]
    fn a_request_the_window_has_not_got_by_that_name_is_not_shown() {
        let mut app = agent_app();
        let moved =
            "the window has no request \"logout\" in a.http; restart it to read the file again";
        assert_eq!(
            shown(&mut app, at("a.http", 1, "logout"), Pane::Request),
            Err(moved.into())
        );
        let gone = "the window has no request \"me\" in a.http; restart it to read the file again";
        assert_eq!(
            shown(&mut app, at("a.http", 5, "me"), Pane::Request),
            Err(gone.into())
        );
        assert!(app.expanded_folders.is_empty());
    }

    #[test]
    fn the_window_stays_where_the_user_is_busy() {
        let busy = |prepare: fn(&mut App)| {
            let mut app = agent_app();
            shown(&mut app, at("a.http", 0, "login"), Pane::Request).unwrap();
            prepare(&mut app);
            let answer = shown(&mut app, at("a.http", 1, "me"), Pane::Response);
            assert_eq!(app.active_request_id.as_deref(), Some("a.http#0"));
            answer.unwrap_err()
        };
        assert_eq!(
            busy(|app| app.help = Some(HelpView {
                layers: vec![],
                scroll: 0
            })),
            "the window is busy: a popup or search is open"
        );
        assert_eq!(
            busy(|app| app.zoom_editor_open = true),
            "the window is busy: an editor is zoomed"
        );
        let edits = "the window is busy: the selected request has edits not yet put in it";
        assert_eq!(busy(|app| type_text(app, "x")), edits);
        assert_eq!(
            busy(|app| app.headers_input = TextArea::new(vec!["X-A: 1".into()])),
            edits
        );
        assert_eq!(
            busy(|app| app.headers_input = TextArea::new(vec!["no colon".into()])),
            edits
        );
        assert_eq!(
            busy(|app| app.body_input = TextArea::new(vec!["{\"a\": 1}".into()])),
            edits
        );
    }

    #[test]
    fn edits_put_in_the_request_or_a_folder_selected_are_not_in_the_way() {
        let mut app = agent_app();
        shown(&mut app, at("a.http", 0, "login"), Pane::Request).unwrap();
        type_text(&mut app, "/x");
        commit_url(&mut app);
        assert_eq!(
            shown(&mut app, at("a.http", 1, "me"), Pane::Request),
            Ok(())
        );
        app.selected_node_idx = 0;
        app.sync_ui_to_selected_node();
        assert!(selected_request(&app).is_none());
        assert_eq!(
            shown(&mut app, at("a.http", 1, "me"), Pane::Request),
            Ok(())
        );
    }

    #[test]
    fn a_request_sent_for_an_agent_shows_as_if_sent_from_the_window() {
        let mut app = agent_app();
        assert!(agent(&mut app, remote::Event::Started(at("a.http", 1, "me"))).is_empty());
        assert_eq!(app.active_request_id.as_deref(), Some("a.http#1"));
        assert!(app.is_loading && app.loading_requests.contains("a.http#1"));
        let effects = agent(
            &mut app,
            remote::Event::Completed(at("a.http", 1, "me"), Ok(response("ok", &[]))),
        );
        assert!(matches!(only(effects).io, Io::RecordHistory(..)));
        assert_eq!(app.active_response.as_ref().unwrap().body, "ok");
        assert!(!app.is_loading);
    }

    #[test]
    fn a_request_sent_while_the_user_is_busy_is_stored_without_moving() {
        let mut app = agent_app();
        app.help = Some(HelpView {
            layers: vec![],
            scroll: 0,
        });
        agent(
            &mut app,
            remote::Event::Started(at("sub/b.http", 0, "list")),
        );
        assert!(app.loading_requests.contains("sub/b.http#0"));
        assert!(app.expanded_folders.is_empty());
        agent(
            &mut app,
            remote::Event::Completed(at("sub/b.http", 0, "list"), Ok(response("bg", &[]))),
        );
        assert_eq!(app.responses["sub/b.http#0"].body, "bg");
    }

    #[test]
    fn a_request_sent_that_the_window_has_not_got_is_left_out() {
        let mut app = agent_app();
        let elsewhere = at("../fixtures/x.http", 0, "list");
        assert!(agent(&mut app, remote::Event::Started(elsewhere.clone())).is_empty());
        let effects = agent(
            &mut app,
            remote::Event::Completed(elsewhere, Ok(response("x", &[]))),
        );
        assert!(effects.is_empty());
        assert!(app.loading_requests.is_empty() && app.responses.is_empty());
        agent(&mut app, remote::Event::Started(at("a.http", 1, "renamed")));
        assert!(app.loading_requests.is_empty());
    }

    #[test]
    fn completed_request_is_stored_and_shown_if_selected() {
        let mut app = app();
        on_ui_message(&mut app, UiMessage::RequestStarted("r1".into()));
        let effects = on_ui_message(
            &mut app,
            UiMessage::RequestCompleted("r1".into(), Ok(response("ok", &[]))),
        );
        assert!(matches!(only(effects).io, Io::RecordHistory(..)));
        assert!(!app.is_loading && !app.loading_requests.contains("r1"));
        assert_eq!(app.active_response.as_ref().unwrap().body, "ok");
        assert!(app.responses.contains_key("r1"));
        assert_eq!(status(&app), "✅ Request completed.");
    }

    #[test]
    fn completed_request_for_other_row_is_only_stored() {
        let mut app = app();
        on_ui_message(
            &mut app,
            UiMessage::RequestCompleted("r2".into(), Ok(response("bg", &[]))),
        );
        assert!(app.responses.contains_key("r2"));
        assert!(app.active_response.is_none() && app.status_message.is_none());
        on_ui_message(
            &mut app,
            UiMessage::RequestCompleted("r2".into(), Err("x".into())),
        );
        assert!(app.status_message.is_none());
    }

    #[test]
    fn completed_request_errors_show_on_status() {
        let mut app = app();
        let effects = on_ui_message(
            &mut app,
            UiMessage::RequestCompleted("r1".into(), Err("refused".into())),
        );
        assert!(effects.is_empty());
        assert_eq!(status(&app), "❌ Request failed: refused");
        assert!(app.active_response.is_none());
    }

    #[test]
    fn response_cookies_are_stored_for_their_host_and_saved() {
        let mut app = app();
        app.cookie_jar = jar(&["example.com old=1"]);
        let effect = only(without_history(on_ui_message(
            &mut app,
            UiMessage::RequestCompleted("r1".into(), Ok(response("", &["sid=2; Path=/"]))),
        )));
        assert!(matches!(effect.io, Io::SaveCookies));
        assert_eq!(
            app.cookie_jar,
            jar(&["example.com old=1", "localhost sid=2; Path=/"])
        );

        after(&mut app, effect.then, Ok(Output::Nothing));
        assert_eq!(status(&app), "✅ Request completed.");
    }

    #[test]
    fn a_cookie_for_another_domain_is_ignored() {
        let mut app = app();
        on_ui_message(
            &mut app,
            UiMessage::RequestCompleted(
                "r1".into(),
                Ok(response("", &["sid=2; Domain=example.com"])),
            ),
        );
        assert!(app.cookie_jar.cookies().is_empty());
    }

    #[test]
    fn cookies_from_an_unparseable_url_are_reported_after_the_result() {
        let mut app = app();
        app.active_request_id = Some("r1".into());
        let mut bad = response("", &["sid=2"]);
        bad.url = "not a url".into();

        let effects = on_ui_message(&mut app, UiMessage::RequestCompleted("r1".into(), Ok(bad)));

        assert!(
            without_history(effects).is_empty(),
            "the response is still recorded"
        );
        assert!(app.cookie_jar.cookies().is_empty());
        assert!(
            status(&app).starts_with("❌ Response cookies not stored: invalid URL"),
            "{}",
            status(&app)
        );
    }

    #[test]
    fn cookies_the_jar_would_not_take_are_named_in_the_status_line() {
        let mut app = app();
        app.active_request_id = Some("r1".into());
        let mut sent = response("{}", &["ok=1", "x=1; Domain=other.com", "y=1; Secure"]);
        sent.headers
            .push(("Set-Cookie".into(), "z=\u{FFFD}".into()));
        on_ui_message(&mut app, UiMessage::RequestCompleted("r1".into(), Ok(sent)));
        assert_eq!(
            status(&app),
            "🍪 Cookie not stored: Domain=other.com is not allowed for host localhost \
             (it must be the host or a parent domain with a dot in it) (and 2 more)"
        );
        assert_eq!(app.cookie_jar.cookies().len(), 1);

        let only_unreadable = response("{}", &["\u{FFFD}"]);
        on_ui_message(
            &mut app,
            UiMessage::RequestCompleted("r1".into(), Ok(only_unreadable)),
        );
        assert_eq!(
            status(&app),
            format!(
                "🍪 Cookie not stored: {}",
                crate::cookies::UNREADABLE_SET_COOKIE
            )
        );
    }

    #[test]
    fn a_response_is_recorded_under_its_folders_and_name_once_it_arrives() {
        let mut app = app();
        app.clock = 1_764_800_000;
        let effects = on_ui_message(
            &mut app,
            UiMessage::RequestCompleted("r2".into(), Ok(response("hi", &[]))),
        );
        let Io::RecordHistory(key, entry) = only(effects).io else {
            panic!("expected RecordHistory");
        };
        assert_eq!(
            (key.folders, key.name.as_str()),
            (vec!["Folder".to_string()], "Two")
        );
        assert_eq!(
            (entry.received_at, &entry.method),
            (1_764_800_000, &HttpMethod::POST)
        );
        assert_eq!(entry.response.body, "hi");

        let gone = UiMessage::RequestCompleted("deleted".into(), Ok(response("x", &[])));
        assert!(
            on_ui_message(&mut app, gone).is_empty(),
            "a request no longer in the tree"
        );
        let failed = UiMessage::RequestCompleted("r1".into(), Err("refused".into()));
        assert!(
            on_ui_message(&mut app, failed).is_empty(),
            "only responses are kept"
        );
    }

    #[test]
    fn a_failed_history_save_is_reported() {
        let mut app = app();
        let effects = on_ui_message(
            &mut app,
            UiMessage::RequestCompleted("r1".into(), Ok(response("", &[]))),
        );
        after(&mut app, only(effects).then, Err("disk full".into()));
        assert_eq!(status(&app), "❌ History not saved: disk full");
    }

    fn history_key(name: &str) -> HistoryKey {
        HistoryKey {
            folders: vec![],
            name: name.into(),
        }
    }

    fn past(body: &str, at: i64) -> HistoryEntry {
        history::entry(HttpMethod::GET, &response(body, &[]), at)
    }

    #[test]
    fn h_on_a_request_reads_its_history_and_opens_it() {
        let mut app = app();
        let effect = only(step(&mut app, ch('h')));
        let Io::LoadHistory(key) = &effect.io else {
            panic!("expected LoadHistory");
        };
        assert_eq!((key.folders.len(), key.name.as_str()), (0, "One"));

        let entries = vec![past("new", 2), past("old", 1)];
        after(&mut app, effect.then, Ok(Output::History(entries.clone())));
        let list = app.history_list.as_ref().expect("the popup opens");
        assert_eq!(
            (list.key.name.as_str(), &list.entries, list.selected),
            ("One", &entries, 0)
        );
    }

    #[test]
    fn history_that_is_empty_or_unreadable_says_so_and_folders_have_none() {
        let mut app = app();
        let then = || Then::ShowHistory {
            key: history_key("One"),
        };
        after(&mut app, then(), Ok(Output::History(vec![])));
        assert_eq!(status(&app), "📜 No history for 'One' yet.");
        after(&mut app, then(), Err("locked".into()));
        assert_eq!(status(&app), "❌ History not read: locked");
        assert!(app.history_list.is_none());

        app.selected_node_idx = 1; // the folder
        assert!(step(&mut app, ch('h')).is_empty());
        assert_eq!(status(&app), "📜 History is kept per request: select one.");
    }

    #[test]
    fn the_history_popup_moves_within_its_rows_and_shows_the_chosen_response() {
        let mut app = app();
        app.is_loading = true;
        app.history_list = Some(HistoryList {
            key: history_key("One"),
            entries: vec![past("new", 86_400), past("old", 0)],
            selected: 0,
        });
        let selected = |app: &App| app.history_list.as_ref().map(|l| l.selected);
        for (key, want) in [('k', 0), ('j', 1), ('j', 1), ('k', 0), ('j', 1)] {
            assert!(step(&mut app, ch(key)).is_empty());
            assert_eq!(selected(&app), Some(want), "after {key}");
        }
        step(&mut app, ch('x'));
        assert_eq!(selected(&app), Some(1), "other keys do nothing");

        step(&mut app, key(KeyCode::Enter));
        assert!(app.history_list.is_none() && !app.is_loading);
        assert_eq!(app.active_response.as_ref().unwrap().body, "old");
        assert_eq!(
            status(&app),
            "📜 'One' as answered at 1970-01-01 00:00:00Z."
        );

        app.history_list = Some(HistoryList {
            key: history_key("One"),
            entries: vec![past("a", 0)],
            selected: 0,
        });
        step(&mut app, key(KeyCode::Down));
        step(&mut app, key(KeyCode::Up));
        step(&mut app, key(KeyCode::Esc));
        assert!(app.history_list.is_none());
    }

    /// An app whose history popup shows `bodies`, newest first, with `selected` chosen.
    fn with_history(bodies: &[&str], selected: usize) -> App<'static> {
        let mut app = app();
        app.history_list = Some(HistoryList {
            key: history_key("One"),
            entries: (bodies.iter().zip((0..).step_by(60)))
                .map(|(body, at)| past(body, 6000 - at))
                .collect(),
            selected,
        });
        app
    }

    fn changed_places(app: &App) -> Vec<String> {
        let comparison = app.comparison.as_ref().expect("the comparison is open");
        let places = comparison.changes.iter().map(|c| c.place.clone());
        places.collect()
    }

    #[test]
    fn d_compares_a_past_response_with_the_newest_and_the_newest_with_the_one_before() {
        let bodies = [r#"{"a": 1}"#, r#"{"a": 1, "b": 1}"#, r#"{"a": 2}"#];
        for (selected, want) in [(0, "$.b"), (1, "$.b"), (2, "$.a")] {
            let mut app = with_history(&bodies, selected);
            assert!(step(&mut app, ch('d')).is_empty());
            assert_eq!(changed_places(&app), [want], "{selected}");
            step(&mut app, key(KeyCode::Esc));
            assert!(app.comparison.is_none(), "back to the history");
            assert_eq!(app.history_list.as_ref().unwrap().selected, selected);
        }
        let mut app = with_history(&["{}"], 0);
        step(&mut app, ch('d'));
        assert!(app.comparison.is_none());
        assert_eq!(
            status(&app),
            "📜 Nothing to compare with: one response is kept."
        );
    }

    #[test]
    fn the_comparison_moves_by_one_change_or_ten() {
        let list = |n: usize| serde_json::to_string(&vec![n; 15]).unwrap();
        let mut app = with_history(&[&list(1), &list(2)], 0);
        step(&mut app, ch('d'));
        let keys = [
            (KeyCode::Char('j'), 1),
            (KeyCode::Down, 2),
            (KeyCode::PageDown, 12),
            (KeyCode::PageDown, 14),
            (KeyCode::Char('k'), 13),
            (KeyCode::PageUp, 3),
            (KeyCode::Up, 2),
            (KeyCode::PageUp, 0),
        ];
        for (code, want) in keys {
            step(&mut app, key(code));
            let selected = app.comparison.as_ref().unwrap().selected;
            assert_eq!(selected, want, "after {code:?}");
        }
    }

    #[test]
    fn a_hidden_field_stays_hidden_in_that_requests_comparisons_until_shown() {
        let bodies = [
            r#"{"id": 3, "a": 3}"#,
            r#"{"id": 2, "a": 2}"#,
            r#"{"id": 1, "a": 2}"#,
        ];
        let mut app = with_history(&bodies, 1);
        step(&mut app, ch('d'));
        assert_eq!(changed_places(&app), ["$.id", "$.a"]);
        step(&mut app, ch('x'));
        assert_eq!(changed_places(&app), ["$.a"]);
        assert_eq!(status(&app), "🙈 $.id is hidden. X shows hidden fields.");

        step(&mut app, key(KeyCode::Esc));
        step(&mut app, ch('j'));
        step(&mut app, ch('d'));
        assert_eq!(changed_places(&app), ["$.a"], "the next comparison too");

        app.history_list.as_mut().unwrap().key = history_key("Two");
        step(&mut app, key(KeyCode::Esc));
        step(&mut app, ch('d'));
        assert_eq!(changed_places(&app), ["$.id", "$.a"], "another request");

        app.history_list.as_mut().unwrap().key = history_key("One");
        step(&mut app, ch('X'));
        assert_eq!(changed_places(&app), ["$.id", "$.a"]);
        assert!(app.hidden_fields.is_empty());
        assert_eq!(status(&app), "Every field is compared again.");
    }

    #[test]
    fn a_line_of_text_or_nothing_at_all_is_not_hidden() {
        let mut app = with_history(&["new", "old"], 0);
        step(&mut app, ch('d'));
        step(&mut app, ch('x'));
        assert_eq!(changed_places(&app), ["line 1"]);
        assert_eq!(
            status(&app),
            "A line of text can't be hidden, only a field."
        );

        let mut app = with_history(&["same", "same"], 0);
        step(&mut app, ch('d'));
        step(&mut app, ch('x'));
        assert!(changed_places(&app).is_empty() && app.hidden_fields.is_empty());
    }

    #[test]
    fn a_failed_cookie_save_after_a_response_is_reported() {
        let mut app = app();
        let effect = only(without_history(on_ui_message(
            &mut app,
            UiMessage::RequestCompleted("r1".into(), Ok(response("", &["sid=2"]))),
        )));

        after(&mut app, effect.then, Err("disk full".into()));

        assert_eq!(status(&app), "❌ Failed to save cookies: disk full");
    }

    #[test]
    fn saves_that_used_to_be_ignored_report_failure() {
        let mut app = app();
        step(&mut app, ctrl('g'));
        let cookies = only(step(&mut app, ctrl('s')));
        after(&mut app, cookies.then, Err("disk full".into()));
        assert_eq!(status(&app), "❌ Save failed: disk full");

        step(&mut app, ctrl('o'));
        type_text(&mut app, "curl http://x/y");
        let import = only(step(&mut app, ctrl('s')));
        after(&mut app, import.then, Err("disk full".into()));
        assert_eq!(status(&app), "❌ Save failed: disk full");
    }

    // --- Parsers ---

    fn lines(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn headers_split_on_first_colon_and_merge_repeats() {
        let h = parse_headers_from_ui(&lines(&[
            "Content-Type: application/json",
            "",
            "X-Url: http://a:1",
            "accept: a",
            "Accept: b",
        ]))
        .unwrap();
        assert_eq!(h.len(), 3);
        assert_eq!(h["Content-Type"], "application/json");
        assert_eq!(h["X-Url"], "http://a:1");
        assert_eq!(h["accept"], "a, b");
    }

    #[test]
    fn a_header_line_without_a_name_and_colon_is_an_error_naming_it() {
        for line in ["Authorization Bearer x", " : no name"] {
            let err = parse_headers_from_ui(&lines(&["A: 1", line])).unwrap_err();
            assert_eq!(
                err,
                format!("header line {:?} needs a name, then ':'", line.trim())
            );
        }
        assert_eq!(
            parse_headers_from_ui(&lines(&["# X-Off: 1", "A: 1"])).unwrap(),
            HashMap::from([("A".to_string(), "1".to_string())]),
            "a # line is a comment"
        );
    }

    #[test]
    fn env_vars_split_on_first_equals_enabled_by_default() {
        let v = parse_env_vars_from_ui(&lines(&["a = 1", "", "# note", "b=x=y"])).unwrap();
        let got: Vec<_> = v
            .iter()
            .map(|e| (e.key.as_str(), e.value.as_str(), e.enabled))
            .collect();
        assert_eq!(got, [("a", "1", true), ("b", "x=y", true)]);
        for junk in ["junk", "=no name"] {
            assert_eq!(
                parse_env_vars_from_ui(&lines(&["a=1", junk])).unwrap_err(),
                format!("variable line {junk:?} needs a name, then '='")
            );
        }
    }

    #[test]
    fn variables_with_an_unreadable_line_are_not_saved_and_the_editor_stays_open() {
        let mut app = app();
        app.env_popup_selected_idx = 1;
        app.env_var_popup_open = true;
        let before = app.environments[0].variables.clone();
        app.env_var_input = tui_textarea::TextArea::new(vec!["a=1".into(), "junk".into()]);
        assert!(step(&mut app, ctrl('s')).is_empty());
        assert!(app.env_var_popup_open);
        assert_eq!(app.environments[0].variables, before);
        assert_eq!(
            status(&app),
            "❌ Not saved: variable line \"junk\" needs a name, then '='"
        );
    }

    #[test]
    fn variables_under_the_private_marker_are_secrets_and_read_back_the_same() {
        let v = parse_env_vars_from_ui(&lines(&[
            "a=1",
            "# note",
            "# private",
            "t=s",
            "# private",
            "u=v",
        ]))
        .unwrap();
        let got: Vec<_> = v.iter().map(|e| (e.key.as_str(), e.private)).collect();
        assert_eq!(got, [("a", false), ("t", true), ("u", true)]);

        let mut env = env("dev");
        env.variables = v;
        let text = variables_text(&env);
        assert_eq!(text, ["a=1", PRIVATE_MARKER, "t=s", "u=v"]);
        assert_eq!(parse_env_vars_from_ui(&text).unwrap(), env.variables);
    }

    #[test]
    fn sending_fills_in_globals_and_values_from_the_files_latest_responses() {
        let mut app = app();
        app.responses
            .insert("r1".into(), response(r#"{"id":5,"tag":"t"}"#, &[]));
        app.globals.insert("token".into(), "x".into());
        app.url_input = tui_input::Input::default()
            .with_value("{{base}}/{{One.response.body.$.id}}?t={{token}}".into());
        app.headers_input = TextArea::from(["X-Tag: {{One.response.body.$.tag}}"]);
        app.body_input = TextArea::from(["{\"t\": \"{{ token }}\"}"]);
        let Io::SendRequest(req, _) = only(step(&mut app, key(KeyCode::Enter))).io else {
            panic!("expected SendRequest");
        };
        let url = crate::sent_url::sent(&req.url);
        assert_eq!(url, "{{base}}/5?t=x", "the environment fills the rest");
        assert_eq!(req.headers["X-Tag"], "t");
        assert_eq!(req.body.content.as_deref(), Some("{\"t\": \"x\"}"));
    }

    fn auth_row(app: &App) -> (auth::Kind, Vec<String>, usize) {
        let form = app.auth_form.as_ref().expect("the auth popup is open");
        let values = form.fields.iter().map(|f| f.value().to_string()).collect();
        (form.kind, values, form.row)
    }

    #[test]
    fn a_sets_bearer_auth_in_the_requests_headers_editor() {
        let mut app = app();
        app.headers_input = TextArea::from(["Accept: */*", "authorization: Bearer old"]);
        step(&mut app, ch('a'));
        assert_eq!(auth_row(&app), (auth::Kind::Bearer, vec!["old".into()], 0));
        step(&mut app, key(KeyCode::Down));
        for _ in 0..3 {
            step(&mut app, key(KeyCode::Backspace));
        }
        type_text(&mut app, "{{tok");
        paste_text(&mut app, "en}}");
        step(&mut app, key(KeyCode::Down));
        assert_eq!(auth_row(&app).2, 1, "the cursor stops at the last field");
        assert!(step(&mut app, key(KeyCode::Enter)).is_empty());
        assert!(app.auth_form.is_none());
        assert_eq!(
            app.headers_input.lines(),
            ["Accept: */*", "Authorization: Bearer {{token}}"]
        );
        assert_eq!(
            status(&app),
            "🔑 Auth set in the headers; Ctrl+S saves the request."
        );
        assert_eq!(
            auth::header_of(&tree_request(&app, "r1").headers),
            None,
            "the tree changes only when the request is saved"
        );
    }

    #[test]
    fn left_and_right_change_the_kind_and_oauth2_starts_at_the_first_config() {
        let mut app = app();
        app.environments[1]
            .auth
            .insert("api".into(), serde_json::Map::new());
        app.active_env_idx = Some(1);
        step(&mut app, ch('a'));
        assert_eq!(auth_row(&app), (auth::Kind::None, vec![], 0));
        step(&mut app, key(KeyCode::Down));
        assert_eq!(auth_row(&app).2, 0, "None has no fields");
        step(&mut app, key(KeyCode::Left));
        assert_eq!(auth_row(&app), (auth::Kind::OAuth2, vec!["api".into()], 0));
        step(&mut app, key(KeyCode::Right));
        step(&mut app, key(KeyCode::Right));
        step(&mut app, key(KeyCode::Right));
        assert_eq!(
            auth_row(&app),
            (auth::Kind::Basic, vec![String::new(), String::new()], 0)
        );
        step(&mut app, key(KeyCode::Down));
        type_text(&mut app, "ada");
        step(&mut app, key(KeyCode::Down));
        type_text(&mut app, "pw");
        step(&mut app, key(KeyCode::Left));
        assert_eq!(
            auth_row(&app).0,
            auth::Kind::Basic,
            "Left in a field moves its cursor"
        );
        step(&mut app, key(KeyCode::Up));
        step(&mut app, key(KeyCode::Up));
        step(&mut app, key(KeyCode::Up));
        assert_eq!(auth_row(&app).2, 0);
        step(&mut app, key(KeyCode::Enter));
        assert_eq!(
            app.headers_input.lines(),
            ["Accept: */*", "Authorization: Basic ada pw"]
        );
    }

    #[test]
    fn esc_closes_the_auth_popup_and_none_removes_the_header() {
        let mut app = app();
        app.headers_input = TextArea::from(["Authorization: Bearer t", "Accept: */*"]);
        step(&mut app, ch('a'));
        step(&mut app, key(KeyCode::Esc));
        assert!(app.auth_form.is_none());
        assert_eq!(app.headers_input.lines()[0], "Authorization: Bearer t");
        step(&mut app, ch('a'));
        step(&mut app, key(KeyCode::Left));
        step(&mut app, key(KeyCode::Enter));
        assert_eq!(app.headers_input.lines(), ["Accept: */*"]);
    }

    #[test]
    fn a_header_the_popup_cannot_show_or_read_is_said() {
        let mut digest = app();
        digest.headers_input = TextArea::from(["Authorization: Digest x"]);
        step(&mut digest, ch('a'));
        assert_eq!(auth_row(&digest).0, auth::Kind::None);
        assert_eq!(
            status(&digest),
            "❗ Its Authorization isn't Bearer, Basic or OAuth2; Enter replaces it."
        );
        let mut bad = app();
        bad.headers_input = TextArea::from(["no colon"]);
        step(&mut bad, ch('a'));
        assert!(bad.auth_form.is_none());
        assert!(
            status(&bad).starts_with("❌ Can't set auth: header line"),
            "{}",
            status(&bad)
        );
        let mut empty = empty_app();
        step(&mut empty, ch('a'));
        assert!(empty.auth_form.is_none());
        assert_eq!(
            status(&empty),
            "🔑 Select a request or folder to set its auth."
        );
    }

    #[test]
    fn auth_on_a_folder_goes_into_each_request_and_new_ones_copy_it() {
        let mut app = app();
        step(&mut app, ch('j'));
        step(&mut app, ch('a'));
        let form = app.auth_form.as_ref().unwrap();
        assert_eq!(
            form.target,
            AuthTarget::Folder {
                id: "f1".into(),
                name: "Folder".into()
            }
        );
        step(&mut app, key(KeyCode::Right));
        step(&mut app, key(KeyCode::Down));
        type_text(&mut app, "t");
        let effect = only(step(&mut app, key(KeyCode::Enter)));
        assert!(matches!(effect.io, Io::SaveCollection));
        assert_report(
            &effect,
            "🔑 Auth set on the 1 request(s) in folder \"Folder\".",
            "❌ Failed to save auth",
        );
        assert_eq!(
            tree_request(&app, "r2").headers["Authorization"],
            "Bearer t"
        );
        assert_eq!(app.folder_auth("f1").as_deref(), Some("Bearer t"));
        step(&mut app, ch('a'));
        assert_eq!(auth_row(&app).1, ["t"], "the popup shows the folder's auth");
        step(&mut app, key(KeyCode::Esc));

        // A request made inside the folder copies its auth; one at the root does not.
        step(&mut app, key(KeyCode::Enter));
        let created = |app: &mut App| {
            let Then::SelectCreated { id, .. } = only(step(app, ctrl('n'))).then else {
                panic!("expected SelectCreated");
            };
            tree_request(app, &id)
        };
        assert_eq!(created(&mut app).headers["Authorization"], "Bearer t");
        app.selected_node_idx = 0;
        assert!(auth::header_of(&created(&mut app).headers).is_none());
    }

    #[test]
    fn y_copies_the_selected_request_as_curl_with_variables_kept() {
        let mut app = app();
        app.url_input = tui_input::Input::default().with_value("{{base}}/x".into());
        app.cookie_jar = jar(&["h sid=1"]);
        let effect = only(step(&mut app, ch('y')));
        assert_report(
            &effect,
            "📋 Copied as curl, {{variables}} kept (Y fills them in).",
            "Copy failed",
        );
        let Io::CopyToClipboard(text) = effect.io else {
            panic!("expected CopyToClipboard");
        };
        assert_eq!(
            text, "curl \\\n  '{{base}}/x' \\\n  -L \\\n  -H 'Accept: */*'",
            "the editors' text, no jar cookies"
        );

        app.active_env_idx = Some(1);
        app.environments[1].accept_invalid_certs = true;
        let Io::CopyToClipboard(text) = only(step(&mut app, ch('y'))).io else {
            panic!("expected CopyToClipboard");
        };
        assert!(text.contains("-k"), "{text}");
    }

    /// `app` with request r1 made a WebSocket request to `ws://h/chat`.
    fn websocket_app() -> App<'static> {
        let mut app = app();
        // Ctrl+Y from GET to WEBSOCKET, the last of the cycle.
        for _ in 0..8 {
            let effect = only(step(&mut app, ctrl('y')));
            after(&mut app, effect.then, Ok(Output::Nothing));
        }
        assert_eq!(tree_request(&app, "r1").method, HttpMethod::WEBSOCKET);
        app.url_input = tui_input::Input::default().with_value("ws://h/chat".into());
        app.body_input = tui_textarea::TextArea::from(["===", "hi"]);
        app
    }

    fn stream_news(app: &mut App, serial: u64, streamed: crate::engine::Streamed) {
        let message = UiMessage::Live {
            id: "r1".into(),
            serial,
            news: LiveNews::Stream(streamed),
        };
        assert!(on_ui_message(app, message).is_empty());
    }

    #[test]
    fn a_stream_is_shown_as_it_comes_x_stops_it_and_its_response_replaces_it() {
        use crate::engine::Streamed;
        let mut app = app();
        app.active_request_id = Some("r1".into());
        let line = |text: &str| {
            Streamed::Line(crate::stream::Line {
                text: text.into(),
                elapsed_ms: 5,
            })
        };
        stream_news(&mut app, 3, Streamed::Began(Box::new(response("", &[]))));
        stream_news(&mut app, 3, line("data: 1"));
        stream_news(&mut app, 2, line("late"));
        assert_eq!(app.streams["r1"].lines.len(), 1);

        app.focus = Focus::Response;
        let effect = only(step(&mut app, ch('x')));
        let Io::StopStream { id, serial } = effect.io else {
            panic!("expected StopStream, got {:?}", effect.io);
        };
        assert_eq!((id.as_str(), serial), ("r1", 3));

        on_ui_message(
            &mut app,
            UiMessage::RequestCompleted("r1".into(), Ok(response("data: 1\n", &[]))),
        );
        assert!(app.streams.is_empty(), "the response is shown now");
        // With no stream left, `x` is the socket's key again.
        assert!(step(&mut app, ch('x')).is_empty());
        assert_eq!(status(&app), NO_SOCKET);
    }

    /// Sends r1 with F5 and returns the socket's serial.
    fn open_r1(app: &mut App) -> u64 {
        let effect = only(step(app, key(KeyCode::F(5))));
        let Io::OpenSocket {
            serial, request, ..
        } = effect.io
        else {
            panic!("expected OpenSocket, got {:?}", effect.io);
        };
        assert_eq!(request.url, "ws://h/chat");
        after(app, effect.then, Ok(Output::Nothing));
        serial
    }

    fn news(app: &mut App, serial: u64, happened: Happened) -> Vec<Effect> {
        on_ui_message(
            app,
            UiMessage::Live {
                id: "r1".into(),
                serial,
                news: LiveNews::Socket(happened),
            },
        )
    }

    fn opened() -> Happened {
        Happened::Opened(crate::live_socket::Handshake {
            url: "ws://h/chat".into(),
            status: 101,
            headers: vec![],
        })
    }

    #[test]
    fn sending_a_websocket_request_opens_its_socket_and_typed_messages_go_to_it() {
        let mut app = websocket_app();
        let serial = open_r1(&mut app);
        assert!(app.sockets["r1"].is_live());
        app.focus = Focus::Response;
        // Not open yet: no line to type on.
        assert!(step(&mut app, ch('i')).is_empty());
        assert!(app.message_line.is_none());
        assert_eq!(status(&app), NO_SOCKET);
        assert!(news(&mut app, serial, opened()).is_empty());

        step(&mut app, ch('i'));
        // The line takes every key, the Response pane's own too, and pastes.
        type_text(&mut app, "xi");
        assert!(paste_text(&mut app, " j").is_empty());
        assert!(step(&mut app, key(KeyCode::Tab)).is_empty());
        let effect = only(step(&mut app, key(KeyCode::Enter)));
        let Io::SocketCommand {
            id,
            serial: to,
            command,
        } = effect.io
        else {
            panic!("expected SocketCommand");
        };
        assert_eq!((id.as_str(), to), ("r1", serial));
        assert_eq!(command, Command::Send("xi j".into()));
        // The line stays open and empty for the next; an empty line sends nothing.
        assert_eq!(app.message_line.as_ref().unwrap().value(), "");
        assert!(step(&mut app, key(KeyCode::Enter)).is_empty());
        assert!(step(&mut app, key(KeyCode::Esc)).is_empty());
        assert!(app.message_line.is_none());

        let effect = only(step(&mut app, ch('x')));
        assert!(matches!(
            effect.io,
            Io::SocketCommand {
                command: Command::Close,
                ..
            }
        ));
    }

    #[test]
    fn a_closed_socket_becomes_the_request_response_and_a_failed_one_says_why() {
        use crate::websocket::{Direction, Message};
        let mut app = websocket_app();
        let serial = open_r1(&mut app);
        news(&mut app, serial, opened());
        app.focus = Focus::Response;
        step(&mut app, ch('i'));
        let message = Message::new(Direction::Received, "hello");
        assert!(news(&mut app, serial, Happened::Message(message)).is_empty());
        // News of an earlier send of the request is stale.
        assert!(news(&mut app, serial + 1, Happened::Ended(Ending::ByYou)).is_empty());
        assert!(app.sockets["r1"].is_open());

        let ending = Ending::ByServer {
            code: Some(1000),
            reason: "done".into(),
        };
        news(&mut app, serial, Happened::Ended(ending));
        assert!(app.message_line.is_none());
        assert_eq!(
            status(&app),
            "🔌 WebSocket closed by the server: 1000 done."
        );
        let response = app.active_response.as_ref().expect("the conversation");
        assert_eq!(response.status_code, 101);
        assert!(
            response
                .body
                .ends_with("< hello\n[closed by the server: 1000 done]")
        );
        // Ended, its keys say there is no socket.
        assert!(step(&mut app, ch('x')).is_empty());
        assert_eq!(status(&app), NO_SOCKET);

        let again = open_r1(&mut app);
        assert_eq!((serial, again), (1, 2), "each send is told apart");
        let serial = again;
        assert!(app.active_response.is_none());
        let failed = Ending::Failed("connection refused".into());
        news(&mut app, serial, Happened::Ended(failed));
        assert_eq!(status(&app), "❌ Request failed: connection refused");
    }

    #[test]
    fn a_socket_that_closes_while_another_request_is_selected_names_its_request() {
        let mut app = websocket_app();
        let serial = open_r1(&mut app);
        news(&mut app, serial, opened());
        let name = tree_request(&app, "r1").name;
        app.active_request_id = Some("elsewhere".into());
        news(&mut app, serial, Happened::Ended(Ending::ByYou));
        assert_eq!(
            status(&app),
            format!("'{name}': 🔌 WebSocket closed by you.")
        );
    }

    #[test]
    fn a_socket_closed_before_its_handshake_says_how() {
        let session = Session::new(1);
        assert_eq!(
            socket_result(&session, &Ending::ByYou),
            Err("closed by you".to_string())
        );
    }

    #[test]
    fn a_websocket_request_is_not_copied_and_the_app_says_why() {
        let mut app = websocket_app();
        assert!(step(&mut app, ch('y')).is_empty());
        assert!(
            status(&app).starts_with("❌ Not copied: WEBSOCKET ws://h/chat is a conversation"),
            "{}",
            status(&app)
        );
    }

    #[test]
    fn y_copies_a_graphql_request_as_the_json_post_it_sends_or_says_why_not() {
        let mut app = app();
        // Ctrl+Y from GET to GRAPHQL, the last of the cycle.
        for _ in 0..7 {
            let effect = only(step(&mut app, ctrl('y')));
            after(&mut app, effect.then, Ok(Output::Nothing));
        }
        assert_eq!(tree_request(&app, "r1").method, HttpMethod::GRAPHQL);
        app.url_input = tui_input::Input::default().with_value("http://h/g".into());
        app.body_input = tui_textarea::TextArea::from(["{ me }", "", "{\"n\": \"{{n}}\"}"]);
        let Io::CopyToClipboard(text) = only(step(&mut app, ch('y'))).io else {
            panic!("expected CopyToClipboard");
        };
        assert!(
            text.ends_with(
                "-H 'Content-Type: application/json' \\\n  --data-raw '{\"query\":\"{ me }\",\"variables\":{\"n\":\"{{n}}\"}}'"
            ),
            "{text}"
        );
        assert!(
            !text.contains("-X"),
            "a POST with a body needs none: {text}"
        );

        app.body_input = tui_textarea::TextArea::from(["{ me }", "", "{\"n\": {{n}}}"]);
        assert!(step(&mut app, ch('y')).is_empty());
        assert!(
            status(&app).starts_with(
                "❌ Not copied: body of POST http://h/g: GraphQL variables are not a JSON object"
            ),
            "{}",
            status(&app)
        );
    }

    #[test]
    fn shift_y_hands_the_shell_the_request_with_variables_filled_and_the_environment() {
        let mut app = app();
        app.globals.insert("g".into(), "G".into());
        app.headers_input = TextArea::from(["X: {{g}}", "cookie: b=2", "COOKIE: a=1"]);
        app.active_env_idx = Some(1);
        let effect = only(step(&mut app, ch('Y')));
        assert_report(
            &effect,
            "📋 Copied as curl with values filled in: it may hold secrets.",
            "Copy failed",
        );
        let Io::CopyFilledCurl {
            request,
            env,
            insecure,
        } = effect.io
        else {
            panic!("expected CopyFilledCurl");
        };
        assert_eq!(request.headers["X"], "G");
        assert_eq!(request.headers["Cookie"], "a=1; b=2");
        assert_eq!(env.unwrap().name, "Prod");
        assert!(!insecure);
    }

    /// `app` with request r1 given `script` as its pre-request script, and the URL editor
    /// reading `{{v}}` and `{{a}}`.
    fn app_with_script(script: &str) -> App<'static> {
        let mut app = app();
        let mut r1 = tree_request(&app, "r1");
        r1.pre_request = vec![crate::models::Handler::Script(script.into())];
        app.update_request_in_tree(&r1);
        app.globals.insert("a".into(), "1".into());
        app.url_input = tui_input::Input::default().with_value("http://h/{{v}}/{{a}}".into());
        app
    }

    /// Runs the scripts `effect` hands the worker, as the worker would, and hands back
    /// what they did.
    #[test]
    fn f8_shows_the_globals_or_says_there_are_none() {
        let mut app = app();
        assert!(step(&mut app, key(KeyCode::F(8))).is_empty());
        assert_eq!(
            (app.globals_view, status(&app)),
            (None, "No globals are set.")
        );
        app.globals = BTreeMap::from([("a".into(), "1".into()), ("b".into(), "2".into())]);
        assert!(step(&mut app, key(KeyCode::F(8))).is_empty());
        assert_eq!(app.globals_view, Some(globals::GlobalsView { selected: 0 }));
        step(&mut app, key(KeyCode::Char('j')));
        step(&mut app, key(KeyCode::Down));
        assert_eq!(app.globals_view, Some(globals::GlobalsView { selected: 1 }));
        step(&mut app, key(KeyCode::Char('k')));
        assert_eq!(app.globals_view, Some(globals::GlobalsView { selected: 0 }));
        assert!(step(&mut app, key(KeyCode::Esc)).is_empty());
        assert_eq!(app.globals_view, None);
        assert_eq!(app.globals.len(), 2, "closing deletes nothing");
    }

    #[test]
    fn d_deletes_the_selected_global_and_saves_saying_so_once_saved() {
        let mut app = app();
        app.globals = BTreeMap::from([("a".into(), "1".into()), ("b".into(), "2".into())]);
        step(&mut app, key(KeyCode::F(8)));
        step(&mut app, key(KeyCode::Down));
        let save = only(step(&mut app, key(KeyCode::Char('d'))));
        assert!(matches!(save.io, Io::SaveGlobals), "{save:?}");
        assert_report(&save, "🧹 Global 'b' cleared.", GLOBALS_NOT_SAVED);
        assert_eq!(app.globals, BTreeMap::from([("a".into(), "1".into())]));
        assert_eq!(app.globals_view, Some(globals::GlobalsView { selected: 0 }));
        only(step(&mut app, key(KeyCode::Char('d'))));
        assert_eq!(
            (app.globals.len(), app.globals_view),
            (0, None),
            "the last closes it"
        );
    }

    #[test]
    fn shift_d_deletes_every_global_and_closes_the_popup() {
        let mut app = app();
        app.globals = BTreeMap::from([("a".into(), "1".into()), ("b".into(), "2".into())]);
        step(&mut app, key(KeyCode::F(8)));
        let save = only(step(&mut app, key(KeyCode::Char('D'))));
        assert!(matches!(save.io, Io::SaveGlobals), "{save:?}");
        assert_report(&save, "🧹 2 globals cleared.", GLOBALS_NOT_SAVED);
        assert_eq!((app.globals.len(), app.globals_view), (0, None));
        after(&mut app, save.then, Err("disk full".into()));
        assert_eq!(status(&app), "❌ Globals not saved: disk full");
    }

    #[test]
    fn with_no_globals_left_the_popup_keys_save_nothing() {
        let mut app = app();
        app.globals_view = Some(globals::GlobalsView::default());
        assert!(step(&mut app, key(KeyCode::Char('d'))).is_empty());
        assert!(clear_globals(&mut app).is_empty());
        assert_eq!(status(&app), "No globals to clear.");
        app.globals_view = None;
        assert!(delete_global(&mut app).is_empty(), "no popup, no delete");
        assert!(move_in_globals(&mut app, 1).is_empty());
        assert_eq!(app.globals_view, None);
    }

    /// Asserts `effect` saves the globals, saying only if that fails.
    fn assert_saves_globals(effect: &Effect) {
        assert!(matches!(effect.io, Io::SaveGlobals), "{effect:?}");
        assert!(
            matches!(effect.then, Then::ReportFailure { failed } if failed == GLOBALS_NOT_SAVED),
            "{effect:?}"
        );
    }

    fn run_scripts(app: &mut App, effect: Effect) -> Vec<Effect> {
        let Io::RunPreRequest {
            pending,
            seen,
            globals,
        } = effect.io
        else {
            panic!("expected RunPreRequest, got {:?}", effect.io);
        };
        let outcome = prerequest::run_all(
            &pending.request.pre_request,
            &crate::shell::read_script_file,
            &seen,
            &globals,
        );
        on_ui_message(app, UiMessage::PreRequestRan(pending, Ok(outcome)))
    }

    #[test]
    fn a_send_runs_the_pre_request_scripts_first_and_fills_what_they_set() {
        let mut app = app_with_script(
            "request.variables.set('v', request.url.tryGetSubstituted().length);
             client.global.set('a', 'changed'); client.log('ran')",
        );
        let effect = only(step(&mut app, key(KeyCode::F(5))));
        let [save, sent]: [Effect; 2] = run_scripts(&mut app, effect).try_into().unwrap();
        assert_saves_globals(&save);
        let Io::SendRequest(req, _) = sent.io else {
            panic!("expected SendRequest");
        };
        // The script saw `{{a}}` filled with the global as it stood: `http://h/{{v}}/1`.
        assert_eq!(crate::sent_url::sent(&req.url), "http://h/16/changed");
        assert_eq!(app.globals["a"], "changed");

        on_ui_message(&mut app, UiMessage::RequestStarted("r1".into()));
        on_ui_message(
            &mut app,
            UiMessage::RequestCompleted("r1".into(), Ok(response("ok", &[]))),
        );
        assert_eq!(
            app.handler_results["r1"].logs,
            ["ran"],
            "shown with the response"
        );
        on_ui_message(
            &mut app,
            UiMessage::HandlersRan("r1".into(), outcome(vec![], &[true])),
        );
        let shown = &app.handler_results["r1"];
        assert_eq!(
            (shown.logs.as_slice(), shown.tests.len()),
            (&["ran".to_string()][..], 1)
        );
        assert!(app.pre_request_logs.is_empty());
    }

    #[test]
    fn a_failing_pre_request_script_stops_the_send_or_copy() {
        for (key_event, refused) in [
            (key(KeyCode::F(5)), "❌ Not sent:"),
            (ch('Y'), "❌ Not copied:"),
        ] {
            let mut app =
                app_with_script("client.global.set('a', 'lost'); throw new Error('no key')");
            let effect = only(step(&mut app, key_event));
            assert!(run_scripts(&mut app, effect).is_empty());
            assert_eq!(
                status(&app),
                format!("{refused} pre-request script failed: Error: no key (unknown at :1:39)")
            );
            assert_eq!(app.globals["a"], "1", "what it set is dropped");
        }
    }

    /// `app` with request r1 a text body, its editor reading `body`.
    fn app_with_body(body: &str) -> App<'static> {
        let mut app = app();
        let mut r1 = tree_request(&app, "r1");
        r1.body.body_type = BodyType::RawText;
        app.update_request_in_tree(&r1);
        app.body_input = tui_textarea::TextArea::from(body.lines());
        app
    }

    #[test]
    fn directives_keep_a_response_out_of_history_and_the_jar_and_note_the_unknown() {
        let mut app = app();
        let mut r1 = tree_request(&app, "r1");
        *r1.directives = crate::directives::read(["# @no-log", "# @no-cookie-jar", "# @what"]);
        app.update_request_in_tree(&r1);
        let effects = on_ui_message(
            &mut app,
            UiMessage::RequestCompleted("r1".into(), Ok(response("ok", &["sid=1"]))),
        );
        assert!(
            effects.is_empty(),
            "no history, no cookies to save: {effects:?}"
        );
        assert_eq!(app.cookie_jar, CookieJar::default());
        assert_eq!(app.responses["r1"].body, "ok", "the response is still kept");
        assert_eq!(status(&app), "📝 directive not used: # @what");
        assert_eq!(
            app.handler_results["r1"].logs,
            ["directive not used: # @what"]
        );

        *r1.directives = Default::default();
        app.update_request_in_tree(&r1);
        on_ui_message(&mut app, UiMessage::RequestStarted("r1".into()));
        let effects = on_ui_message(
            &mut app,
            UiMessage::RequestCompleted("r1".into(), Ok(response("ok", &["sid=1"]))),
        );
        assert_eq!(effects.len(), 2, "history and cookies: {effects:?}");
        assert_ne!(app.cookie_jar, CookieJar::default());
        assert!(!app.handler_results.contains_key("r1"));
    }

    #[test]
    fn a_sent_request_saves_its_response_and_finds_its_handler_file_from_its_folder() {
        let mut app = app();
        let mut r1 = tree_request(&app, "r1");
        r1.save_to = Some(Box::new(crate::models::SaveTo {
            path: "./out/{{who}}-{{env_name}}.json".into(),
            overwrite: false,
        }));
        r1.response_handlers = vec![crate::models::Handler::File("./check.js".into())];
        app.update_request_in_tree(&r1);
        app.globals.insert("who".into(), "ann".into());
        let mut dev = env("dev");
        dev.variables[0].key = "env_name".into();
        dev.variables[0].value = "dev".into();
        app.environments = vec![dev];
        app.active_env_idx = Some(0);
        let Io::SendRequest(..) = only(step(&mut app, key(KeyCode::F(5)))).io else {
            panic!("expected a send");
        };
        let effects = without_history(on_ui_message(
            &mut app,
            UiMessage::RequestCompleted("r1".into(), Ok(response("ok", &[]))),
        ));
        let [handlers, saved] = &effects[..] else {
            panic!("{effects:?}");
        };
        let Io::RunHandlers { handlers, .. } = &handlers.io else {
            panic!("{handlers:?}");
        };
        assert_eq!(
            handlers,
            &[crate::models::Handler::File("http/check.js".into())]
        );
        let Io::SaveResponse { save, bytes } = &saved.io else {
            panic!("{saved:?}");
        };
        assert_eq!(
            (save.path.as_str(), save.overwrite, &bytes[..]),
            ("http/out/ann-dev.json", false, &b"ok"[..]),
            "filled in as it was sent, from the request's folder"
        );
        after(
            &mut app,
            Then::SavedByRequest { id: "r1".into() },
            Ok(Output::Text("http/out/ann-dev-1.json".into())),
        );
        assert_eq!(status(&app), "💾 Response saved to http/out/ann-dev-1.json");
        on_ui_message(
            &mut app,
            UiMessage::HandlersRan("r1".into(), outcome(vec![], &[true])),
        );
        let shown = &app.handler_results["r1"];
        assert_eq!(
            (shown.logs.as_slice(), shown.tests.len()),
            (
                &["Response saved to http/out/ann-dev-1.json".to_string()][..],
                1
            ),
            "a handler's summary in the status line can't hide where it went"
        );
        after(
            &mut app,
            Then::SavedByRequest { id: "r1".into() },
            Err("write x: denied".into()),
        );
        assert_eq!(status(&app), "❌ Response not saved: write x: denied");
        assert_eq!(app.handler_results["r1"].tests.len(), 1, "the tests stay");
        assert_eq!(app.handler_results["r1"].logs.len(), 2);
        assert!(app.pending_saves.is_empty(), "the save is used up");

        let Io::SendRequest(..) = only(step(&mut app, key(KeyCode::F(5)))).io else {
            panic!("expected a send");
        };
        let failed = on_ui_message(
            &mut app,
            UiMessage::RequestCompleted("r1".into(), Err("refused".into())),
        );
        assert!(failed.is_empty(), "no response, nothing saved");
        assert!(app.pending_saves.is_empty());
    }

    #[test]
    fn a_body_file_is_sent_from_the_requests_folder() {
        let mut app = app_with_body("< ./photo.bin");
        let Io::SendRequest(request, _) = only(step(&mut app, key(KeyCode::F(5)))).io else {
            panic!("expected a send");
        };
        assert_eq!(request.body.content.as_deref(), Some("< http/photo.bin"));
        let mut app = app_with_body("< ./photo.bin");
        let Io::CopyToClipboard(text) = only(step(&mut app, ch('y'))).io else {
            panic!("expected a copy");
        };
        assert!(text.ends_with("--data-binary @http/photo.bin"), "{text}");
    }

    #[test]
    fn a_filled_body_file_is_read_by_the_worker_before_the_send() {
        for (key_event, refused) in [
            (key(KeyCode::F(5)), "❌ Not sent:"),
            (ch('Y'), "❌ Not copied:"),
        ] {
            let mut app = app_with_body("<@ ./order.json");
            let Io::RunPreRequest { pending, .. } = only(step(&mut app, key_event)).io else {
                panic!("expected the worker to read the file");
            };
            assert_eq!(
                pending.request.body.content.as_deref(),
                Some("<@ http/order.json")
            );
            let gone = "body file \"http/order.json\": not found".to_string();
            assert!(
                on_ui_message(&mut app, UiMessage::PreRequestRan(pending, Err(gone))).is_empty()
            );
            assert_eq!(
                status(&app),
                format!("{refused} body file \"http/order.json\": not found")
            );
        }
    }

    #[test]
    fn shift_y_runs_the_pre_request_scripts_before_copying() {
        let mut app = app_with_script("request.variables.set('v', 'x'); client.log('kept out')");
        let effect = only(step(&mut app, ch('Y')));
        let copied = only(run_scripts(&mut app, effect));
        assert_report(
            &copied,
            "📋 Copied as curl with values filled in: it may hold secrets.",
            "Copy failed",
        );
        let Io::CopyFilledCurl { request, .. } = copied.io else {
            panic!("expected CopyFilledCurl");
        };
        assert_eq!(crate::sent_url::sent(&request.url), "http://h/x/1");
        assert!(
            app.pre_request_logs.is_empty(),
            "a copy has no response to show them with"
        );
    }

    #[test]
    fn copying_as_curl_needs_a_readable_selected_request() {
        let mut empty = empty_app();
        assert!(step(&mut empty, ch('y')).is_empty());
        assert_eq!(status(&empty), "📋 Select a request to copy it as curl.");

        let mut bad_header = app();
        bad_header.headers_input = TextArea::from(["no colon"]);
        assert!(step(&mut bad_header, ch('Y')).is_empty());
        let why = status(&bad_header);
        assert!(why.starts_with("❌ Not copied: header line"), "{why}");

        let mut unfilled = app();
        unfilled.body_input = TextArea::from(["{{Two.response.body.*}}"]);
        assert!(step(&mut unfilled, ch('Y')).is_empty());
        assert_eq!(
            status(&unfilled),
            "❌ Not copied: {{Two.response.body.*}}: no request named 'Two' in this file"
        );
    }

    #[test]
    fn a_request_variable_that_cannot_be_filled_stops_the_send() {
        let mut app = app();
        for (text, why) in [
            (
                "{{Two.response.body.*}}",
                "no request named 'Two' in this file",
            ),
            (
                "{{One.response.body.*}}",
                "'One' has no response yet; send it first",
            ),
        ] {
            app.body_input = TextArea::from([text]);
            assert!(step(&mut app, key(KeyCode::Enter)).is_empty(), "{text}");
            assert_eq!(status(&app), format!("❌ Not sent: {text}: {why}"));
        }
        app.body_input = TextArea::from(["{}"]);
        app.headers_input = TextArea::from(["A: {{One.response.body.*}}"]);
        assert!(step(&mut app, key(KeyCode::Enter)).is_empty());
        app.headers_input = TextArea::from(["A: 1"]);
        app.url_input = tui_input::Input::default().with_value("{{One.response.body.*}}".into());
        assert!(step(&mut app, key(KeyCode::Enter)).is_empty());
    }

    /// `app` with request r1 holding one response handler.
    fn app_with_handler() -> App<'static> {
        let mut app = app();
        let mut r1 = tree_request(&app, "r1");
        r1.response_handlers = vec![crate::models::Handler::Script("1".into())];
        app.update_request_in_tree(&r1);
        app.globals.insert("a".into(), "1".into());
        app
    }

    #[test]
    fn a_response_runs_its_requests_handlers_from_the_globals_as_they_stand() {
        let mut app = app_with_handler();
        let effects = without_history(on_ui_message(
            &mut app,
            UiMessage::RequestCompleted("r1".into(), Ok(response("ok", &[]))),
        ));
        let Io::RunHandlers {
            id,
            handlers,
            response: sent,
            scope,
        } = only(effects).io
        else {
            panic!("expected RunHandlers");
        };
        assert_eq!((id.as_str(), handlers.len()), ("r1", 1));
        assert_eq!(
            (sent.body.as_str(), scope.globals),
            ("ok", app.globals.clone())
        );
        assert_eq!(
            app.active_response.as_ref().unwrap().body,
            "ok",
            "shown first"
        );

        let failed = on_ui_message(
            &mut app,
            UiMessage::RequestCompleted("r1".into(), Err("refused".into())),
        );
        assert!(failed.is_empty(), "no response, no handlers");
    }

    fn outcome(changes: Vec<handler::GlobalChange>, passed: &[bool]) -> HandlerOutcome {
        HandlerOutcome {
            changes,
            tests: passed
                .iter()
                .map(|&passed| handler::TestResult {
                    name: "t".into(),
                    passed,
                    message: None,
                })
                .collect(),
            logs: vec![],
            error: None,
        }
    }

    #[test]
    fn what_handlers_did_is_applied_kept_and_summed_up() {
        use handler::GlobalChange::{Clear, Set};
        let mut app = app_with_handler();
        let ran = outcome(
            vec![
                Set {
                    name: "b".into(),
                    value: "2".into(),
                },
                Clear { name: "a".into() },
            ],
            &[true],
        );
        let save = only(on_ui_message(
            &mut app,
            UiMessage::HandlersRan("r1".into(), ran.clone()),
        ));
        assert_saves_globals(&save);
        assert_eq!(app.globals, BTreeMap::from([("b".into(), "2".into())]));
        assert_eq!(app.handler_results["r1"], ran);
        assert_eq!(status(&app), "✅ 1 test passed");

        let unchanged = UiMessage::HandlersRan("r2".into(), outcome(vec![], &[false]));
        assert!(
            on_ui_message(&mut app, unchanged).is_empty(),
            "nothing to save"
        );
        assert_eq!(status(&app), "'Two': ❌ 1 of 1 tests failed: t");
        app.status_message = None;
        on_ui_message(
            &mut app,
            UiMessage::HandlersRan("gone".into(), outcome(vec![], &[])),
        );
        assert_eq!(app.status_message, None, "nothing to say");
        assert!(app.handler_results.contains_key("gone"));
    }

    #[test]
    fn a_handlers_report_goes_when_its_response_is_replaced() {
        let mut app = app_with_handler();
        let ran = |app: &mut App| {
            on_ui_message(
                app,
                UiMessage::HandlersRan("r1".into(), outcome(vec![], &[true])),
            );
        };
        ran(&mut app);
        on_ui_message(&mut app, UiMessage::RequestStarted("r1".into()));
        assert!(app.handler_results.is_empty(), "a new response is coming");
        ran(&mut app);
        app.history_list = Some(HistoryList {
            key: history_key("One"),
            entries: vec![past("old", 0)],
            selected: 0,
        });
        step(&mut app, key(KeyCode::Enter));
        assert!(app.handler_results.is_empty(), "a past response is shown");
    }

    // --- Request search in the sidebar ---

    fn send(app: &mut App, key: KeyEvent) -> Vec<Effect> {
        handle(app, UserInput::Key(key))
    }

    fn search(app: &mut App, text: &str) {
        for c in text.chars() {
            assert!(send(app, ch(c)).is_empty());
        }
    }

    fn selected_id(app: &App) -> Option<String> {
        selected_node(app).map(|node| node.id)
    }

    fn visible_ids(app: &App) -> Vec<String> {
        app.get_visible_nodes().into_iter().map(|n| n.id).collect()
    }

    #[test]
    fn slash_in_the_sidebar_opens_the_search_on_the_whole_tree() {
        let mut app = app();
        assert!(send(&mut app, ch('/')).is_empty());
        assert!(app.tree_search.is_some());
        assert_eq!(visible_ids(&app), ["r1", "f1"]);
        assert_eq!(selected_id(&app).as_deref(), Some("r1"));
    }

    #[test]
    fn typing_shows_the_found_requests_and_selects_the_first() {
        let mut app = app();
        send(&mut app, ch('/'));
        search(&mut app, "post two");
        assert_eq!(
            visible_ids(&app),
            ["f1", "r2"],
            "the folder opens around it"
        );
        assert_eq!(selected_id(&app).as_deref(), Some("r2"));
        assert_eq!(app.active_request_id.as_deref(), Some("r2"));
        assert!(
            !app.expanded_folders.contains("f1"),
            "the tree's own folders stay as they were"
        );
    }

    #[test]
    fn up_and_down_move_through_what_is_found() {
        let mut app = app();
        send(&mut app, ch('/'));
        search(&mut app, "h/r");
        assert_eq!(visible_ids(&app), ["r1", "f1", "r2"]);
        send(&mut app, key(KeyCode::Down));
        assert_eq!(selected_id(&app).as_deref(), Some("f1"));
        send(&mut app, key(KeyCode::Down));
        assert_eq!(selected_id(&app).as_deref(), Some("r2"));
        send(&mut app, key(KeyCode::Up));
        assert_eq!(selected_id(&app).as_deref(), Some("f1"));
    }

    #[test]
    fn enter_goes_to_the_request_in_the_whole_tree() {
        let mut app = app();
        send(&mut app, ch('/'));
        search(&mut app, "two");
        assert!(send(&mut app, key(KeyCode::Enter)).is_empty());
        assert!(app.tree_search.is_none());
        assert_eq!(visible_ids(&app), ["r1", "f1", "r2"]);
        assert!(app.expanded_folders.contains("f1"));
        assert_eq!(selected_id(&app).as_deref(), Some("r2"));
        assert_eq!(app.active_request_id.as_deref(), Some("r2"));
    }

    #[test]
    fn esc_brings_back_the_tree_and_the_row_as_they_were() {
        let mut app = app();
        send(&mut app, key(KeyCode::Down));
        send(&mut app, ch('/'));
        search(&mut app, "one");
        assert_eq!(selected_id(&app).as_deref(), Some("r1"));
        assert!(send(&mut app, key(KeyCode::Esc)).is_empty());
        assert!(app.tree_search.is_none());
        assert_eq!(visible_ids(&app), ["r1", "f1"]);
        assert_eq!(selected_id(&app).as_deref(), Some("f1"));
    }

    #[test]
    fn clearing_the_query_selects_the_row_from_before_the_search() {
        let mut app = app();
        send(&mut app, key(KeyCode::Down));
        send(&mut app, ch('/'));
        search(&mut app, "one");
        send(&mut app, key(KeyCode::Backspace));
        send(&mut app, key(KeyCode::Backspace));
        assert_eq!(
            selected_id(&app).as_deref(),
            Some("r1"),
            "\"o\" still finds"
        );
        send(&mut app, key(KeyCode::Backspace));
        assert_eq!(visible_ids(&app), ["r1", "f1"]);
        assert_eq!(selected_id(&app).as_deref(), Some("f1"));
    }

    #[test]
    fn a_paste_searches_like_typing() {
        let mut app = app();
        send(&mut app, ch('/'));
        assert!(handle(&mut app, UserInput::Paste("two".into())).is_empty());
        assert_eq!(app.tree_search.as_ref().unwrap().query.value(), "two");
        assert_eq!(selected_id(&app).as_deref(), Some("r2"));
    }

    #[test]
    fn enter_with_nothing_found_goes_back_and_says_so() {
        let mut app = app();
        send(&mut app, key(KeyCode::Down));
        send(&mut app, ch('/'));
        search(&mut app, "qz");
        assert!(visible_ids(&app).is_empty());
        send(&mut app, key(KeyCode::Enter));
        assert!(app.tree_search.is_none());
        assert_eq!(selected_id(&app).as_deref(), Some("f1"));
        assert_eq!(
            status(&app),
            "❗ No request matches; back to the tree as it was."
        );
    }

    #[test]
    fn keys_that_do_not_change_the_query_keep_the_selection() {
        let mut app = app();
        send(&mut app, ch('/'));
        search(&mut app, "h/r");
        send(&mut app, key(KeyCode::Down));
        send(&mut app, key(KeyCode::Left));
        assert_eq!(selected_id(&app).as_deref(), Some("f1"));
    }

    // --- Mouse ---

    /// Draws `app` on a 100×40 screen, as the app does before reading the next input, so
    /// clicks land on what was drawn.
    fn drawn(app: &mut App) {
        use ratatui::{Terminal, backend::TestBackend};
        let mut terminal = Terminal::new(TestBackend::new(100, 40)).unwrap();
        terminal.draw(|f| crate::ui::render(f, app)).unwrap();
    }

    fn mouse_at(app: &mut App, gesture: Gesture, x: u16, y: u16, ms: u64) -> Vec<Effect> {
        drawn(app);
        handle(
            app,
            UserInput::Mouse(Mouse {
                gesture,
                at: ratatui::layout::Position::new(x, y),
                ms,
            }),
        )
    }

    fn click(app: &mut App, x: u16, y: u16, ms: u64) -> Vec<Effect> {
        mouse_at(app, Gesture::Click, x, y, ms)
    }

    /// The screen cell of row `row` of the sidebar's list.
    fn sidebar_row(app: &mut App, row: u16) -> (u16, u16) {
        drawn(app);
        (app.areas.sidebar.x + 2, app.areas.sidebar.y + 1 + row)
    }

    #[test]
    fn a_click_on_a_row_selects_it_and_a_double_click_does_what_enter_does() {
        let mut app = app();
        app.focus = Focus::BodyEditor;
        let (x, y) = sidebar_row(&mut app, 1);
        assert!(click(&mut app, x, y, 1000).is_empty());
        assert_eq!(selected_id(&app).as_deref(), Some("f1"));
        assert_eq!(app.focus, Focus::Sidebar);
        assert!(!app.expanded_folders.contains("f1"));

        click(&mut app, x, y, 1300);
        assert!(app.expanded_folders.contains("f1"), "a double click opens");
        click(&mut app, x, y, 1500);
        assert!(
            app.expanded_folders.contains("f1"),
            "a third click is one click"
        );
        click(&mut app, x, y, 2100);
        assert!(
            app.expanded_folders.contains("f1"),
            "too slow to be a double"
        );

        let (x, y) = sidebar_row(&mut app, 0);
        click(&mut app, x, y, 3000);
        let sent = click(&mut app, x, y, 3100);
        assert_eq!(selected_id(&app).as_deref(), Some("r1"));
        assert!(
            sent.iter().any(|e| matches!(e.io, Io::SendRequest(..))),
            "a double click on a request sends it, as Enter does"
        );
    }

    #[test]
    fn a_click_on_the_selected_row_keeps_the_edits_not_yet_saved() {
        let mut app = app();
        app.body_input = TextArea::new(vec!["edited".into()]);
        let (x, y) = sidebar_row(&mut app, 0);
        click(&mut app, x, y, 1000);
        assert_eq!(app.body_input.lines(), ["edited"]);
    }

    #[test]
    fn a_click_below_the_last_row_only_focuses_the_sidebar() {
        let mut app = app();
        app.focus = Focus::UrlBar;
        let (x, y) = sidebar_row(&mut app, 9);
        click(&mut app, x, y, 1000);
        let effects = click(&mut app, x, y, 1100);
        assert!(effects.is_empty(), "nothing is sent");
        assert_eq!(app.focus, Focus::Sidebar);
        assert_eq!(selected_id(&app).as_deref(), Some("r1"));
    }

    #[test]
    fn a_click_elsewhere_between_two_clicks_on_a_row_ends_the_double_click() {
        let mut app = app();
        let (x, y) = sidebar_row(&mut app, 1);
        click(&mut app, x, y, 1000);
        // The sidebar's border: a click on no row.
        let border = app.areas.sidebar.x;
        click(&mut app, border, y, 1100);
        click(&mut app, x, y, 1200);
        assert!(!app.expanded_folders.contains("f1"));
        mouse_at(&mut app, Gesture::ScrollDown, x, y, 1250);
        click(&mut app, x, y, 1300);
        assert!(
            app.expanded_folders.contains("f1"),
            "the wheel between keeps the first click"
        );
    }

    #[test]
    fn a_click_in_a_text_field_focuses_it_and_puts_the_cursor_there() {
        let mut app = app();
        drawn(&mut app);
        let url = app.areas.url;
        click(&mut app, url.x + 1 + 4, url.y + 1, 0);
        assert_eq!(app.focus, Focus::UrlBar);
        assert_eq!(app.url_input.cursor(), 4);
        click(&mut app, url.right() - 2, url.y + 1, 0);
        assert_eq!(
            app.url_input.cursor(),
            app.url_input.value().chars().count(),
            "past the end of the text: at its end"
        );

        app.body_input = TextArea::new(vec!["{".into(), "  \"a\": 1".into(), "}".into()]);
        drawn(&mut app);
        let body = app.areas.body;
        click(&mut app, body.x + 1 + 3, body.y + 1 + 1, 0);
        assert_eq!(app.focus, Focus::BodyEditor);
        assert_eq!(app.body_input.cursor(), (1, 3));
        click(&mut app, body.x + 1 + 30, body.y + 1 + 5, 0);
        assert_eq!(
            app.body_input.cursor(),
            (2, 1),
            "below the text: its last line"
        );

        let headers = app.areas.headers;
        click(&mut app, headers.x + 1, headers.y + 1, 0);
        assert_eq!(app.focus, Focus::HeadersEditor);
        assert_eq!(app.headers_input.cursor(), (0, 0));
    }

    #[test]
    fn a_click_in_a_scrolled_editor_lands_on_the_line_shown_there() {
        let mut app = app();
        app.focus = Focus::BodyEditor;
        app.body_input = TextArea::new((0..40).map(|n| format!("line {n}")).collect());
        app.body_input.move_cursor(CursorMove::Bottom);
        drawn(&mut app);
        let body = app.areas.body;
        let shown = body.height - 2;
        click(&mut app, body.x + 1 + 2, body.y + 1, 0);
        assert_eq!(app.body_input.cursor(), (usize::from(40 - shown), 2));
        click(&mut app, body.x + 1, body.bottom() - 2, 0);
        assert_eq!(app.body_input.cursor(), (39, 0));
    }

    #[test]
    fn a_click_on_the_method_runs_the_next_method_action() {
        let mut app = app();
        drawn(&mut app);
        let method = app.areas.method;
        assert_eq!(method.width, "[GET]".len() as u16);
        click(&mut app, method.x, method.y, 0);
        assert_eq!(tree_request(&app, "r1").method, HttpMethod::POST);
        let response = app.areas.response;
        click(&mut app, response.x + 3, response.y + 2, 0);
        assert_eq!(app.focus, Focus::Response);
    }

    #[test]
    fn the_wheel_over_the_sidebar_moves_the_selection() {
        let mut app = app();
        let (x, y) = sidebar_row(&mut app, 0);
        mouse_at(&mut app, Gesture::ScrollDown, x, y, 0);
        assert_eq!(selected_id(&app).as_deref(), Some("f1"));
        mouse_at(&mut app, Gesture::ScrollUp, x, y, 0);
        assert_eq!(selected_id(&app).as_deref(), Some("r1"));
        assert_eq!(app.focus, Focus::Sidebar, "the wheel does not focus");
    }

    #[test]
    fn the_mouse_does_nothing_when_off_or_under_a_popup_or_a_zoomed_editor() {
        let blocked: [fn(&mut App); 4] = [
            |app| app.mouse = false,
            |app| app.env_popup_open = true,
            |app| {
                app.focus = Focus::BodyEditor;
                app.zoom_editor_open = true;
            },
            |app| {
                open_tree_search(app);
            },
        ];
        for (n, block) in blocked.into_iter().enumerate() {
            let mut app = app();
            app.focus = Focus::UrlBar;
            let (x, y) = sidebar_row(&mut app, 1);
            block(&mut app);
            let (selected, focus) = (selected_id(&app), app.focus);
            assert!(click(&mut app, x, y, 0).is_empty());
            mouse_at(&mut app, Gesture::ScrollDown, x, y, 0);
            assert_eq!(selected_id(&app), selected, "case {n}");
            assert_eq!(app.focus, focus, "case {n}");
        }
    }

    #[test]
    fn f9_turns_the_mouse_off_and_back_on() {
        let mut app = app();
        app.last_click = Some((0, 5));
        let off = only(step(&mut app, key(KeyCode::F(9))));
        assert!(matches!(off.io, Io::CaptureMouse(false)));
        assert_report(&off, "Mouse off: drag to select text as usual", "❌ Mouse");
        assert!(!app.mouse);
        assert_eq!(app.last_click, None);
        app.env_popup_open = true;
        let on = only(step(&mut app, key(KeyCode::F(9))));
        assert!(matches!(on.io, Io::CaptureMouse(true)));
        assert_report(&on, "Mouse on", "❌ Mouse");
        assert!(app.mouse, "F9 works in popups too");
    }

    /// `app` with its first environment, active, presenting a client certificate whose key
    /// has `passphrase`.
    fn with_locked_key(app: &mut App, passphrase: Option<&str>) {
        app.environments[0].client_certificate = Some(crate::client_cert::ClientCertificate {
            certificate: "me.p12".into(),
            key: None,
            passphrase: passphrase.map(Passphrase::new),
        });
        app.active_env_idx = Some(0);
    }

    fn lock(wrong: bool) -> crate::client_cert::Lock {
        crate::client_cert::Lock {
            environment: "Dev".into(),
            file: "me.p12".into(),
            wrong,
        }
    }

    fn passphrase_of(env: &Environment) -> Option<Passphrase> {
        env.client_certificate.as_ref()?.passphrase.clone()
    }

    /// Sends the selected request, and has the shell answer that its key is locked.
    fn held(app: &mut App, wrong: bool) {
        let effect = only(step(app, key(KeyCode::F(5))));
        let Io::SendRequest(..) = effect.io else {
            panic!("expected a send: {effect:?}");
        };
        after(app, effect.then, Ok(Output::Locked(lock(wrong))));
    }

    #[test]
    fn a_send_held_for_a_locked_key_asks_then_sends_with_the_passphrase_typed() {
        let mut app = app();
        with_locked_key(&mut app, None);
        held(&mut app, false);
        let unlock = app.unlock.as_ref().expect("the passphrase popup");
        assert_eq!(unlock.lock, lock(false));
        assert_eq!(unlock.request.id, "r1");

        type_text(&mut app, "s3cr");
        paste_text(&mut app, "et");
        let effect = only(step(&mut app, key(KeyCode::Enter)));
        let Io::SendRequest(req, Some(env)) = &effect.io else {
            panic!("expected the send again: {effect:?}");
        };
        assert_eq!(req.id, "r1");
        assert_eq!(passphrase_of(env), Some(Passphrase::new("s3cret")));
        assert_eq!(
            passphrase_of(&app.environments[0]),
            Some(Passphrase::new("s3cret")),
            "kept for the next send"
        );
        assert_eq!(passphrase_of(&app.environments[1]), None);
        assert!(app.unlock.is_none());
        let Then::SentUnlessLocked(again, _) = effect.then else {
            panic!("the send again is checked too");
        };
        assert_eq!(again.id, "r1");
    }

    #[test]
    fn a_wrong_passphrase_is_forgotten_and_asked_for_again() {
        let mut app = app();
        with_locked_key(&mut app, Some("guess"));
        held(&mut app, true);
        assert_eq!(app.unlock.as_ref().map(|u| u.lock.wrong), Some(true));
        assert_eq!(passphrase_of(&app.environments[0]), None);
        assert_eq!(app.unlock.as_ref().unwrap().passphrase.value(), "");
    }

    #[test]
    fn esc_at_the_passphrase_drops_the_send_and_says_why() {
        let mut app = app();
        with_locked_key(&mut app, None);
        held(&mut app, false);
        app.pending_saves.insert(
            "r1".into(),
            crate::models::SaveTo {
                path: "out.json".into(),
                overwrite: false,
            },
        );
        assert!(step(&mut app, key(KeyCode::Esc)).is_empty());
        assert!(app.unlock.is_none());
        assert!(!app.pending_saves.contains_key("r1"));
        assert_eq!(
            status(&app),
            "❌ Not sent: the \"Dev\" environment's key \"me.p12\" needs its passphrase"
        );
    }

    #[test]
    fn a_send_the_shell_made_or_failed_asks_for_nothing() {
        for result in [Ok(Output::Nothing), Err("worker gone".to_string())] {
            let mut app = app();
            with_locked_key(&mut app, None);
            let effect = only(step(&mut app, key(KeyCode::F(5))));
            after(&mut app, effect.then, result);
            assert!(app.unlock.is_none());
        }
    }

    #[test]
    fn keys_at_the_passphrase_popup_type_into_it_not_the_panes() {
        let mut app = app();
        with_locked_key(&mut app, None);
        held(&mut app, false);
        let url = app.url_input.value().to_string();
        type_text(&mut app, "q?x");
        step(&mut app, key(KeyCode::Backspace));
        assert_eq!(app.unlock.as_ref().unwrap().passphrase.value(), "q?");
        assert_eq!(app.url_input.value(), url);
        assert!(
            !matches!(app.current_screen, CurrentScreen::Exiting),
            "q doesn't quit"
        );
    }

    /// Has a sign-in ask the user of `app`, for request `r1`; what they paste comes on the
    /// receiver.
    fn asked_to_sign_in(
        app: &mut App,
        prompt: Prompt,
    ) -> tokio::sync::mpsc::UnboundedReceiver<String> {
        let (pasted, answers) = tokio::sync::mpsc::unbounded_channel();
        let ask = crate::sign_in::Ask {
            request: "r1".into(),
            config: "api".into(),
            prompt,
            pasted,
        };
        assert!(on_ui_message(app, UiMessage::SignIn(News::Asked(ask))).is_empty());
        answers
    }

    fn sign_in_page() -> Prompt {
        Prompt::Page {
            url: "https://idp/auth".into(),
            after: "Then paste.".into(),
        }
    }

    #[test]
    fn enter_opens_the_sign_in_page_or_hands_over_the_address_pasted() {
        let mut app = app();
        let mut answers = asked_to_sign_in(&mut app, sign_in_page());
        let opened = only(step(&mut app, key(KeyCode::Enter)));
        assert!(matches!(&opened.io, Io::OpenBrowser(url) if url == "https://idp/auth"));
        assert_report(
            &opened,
            "Opened the sign-in page in your browser.",
            "❌ Browser",
        );
        assert!(answers.try_recv().is_err());

        paste_text(&mut app, "https://x/?code=");
        type_text(&mut app, "q");
        assert!(step(&mut app, key(KeyCode::Enter)).is_empty());
        assert_eq!(answers.try_recv().as_deref(), Ok("https://x/?code=q"));
        on_ui_message(&mut app, UiMessage::SignIn(News::Note("no code".into())));
        let open = app.sign_in.as_ref().unwrap();
        assert_eq!(open.note.as_deref(), Some("no code"));
        assert_eq!(open.pasted.value(), "", "ready for another");

        let copied = only(step(&mut app, ctrl('k')));
        assert!(matches!(&copied.io, Io::CopyToClipboard(url) if url == "https://idp/auth"));
        assert_report(&copied, "Copied the sign-in address.", "❌ Clipboard");
        on_ui_message(&mut app, UiMessage::SignIn(News::Done));
        assert!(app.sign_in.is_none());
    }

    #[test]
    fn a_device_code_popup_takes_no_text() {
        let mut app = app();
        let device = Prompt::Device {
            url: "https://idp/d".into(),
            code: "AB-1".into(),
        };
        let mut answers = asked_to_sign_in(&mut app, device);
        type_text(&mut app, "q");
        paste_text(&mut app, "x");
        let opened = only(step(&mut app, key(KeyCode::Enter)));
        assert!(matches!(&opened.io, Io::OpenBrowser(url) if url == "https://idp/d"));
        assert!(answers.try_recv().is_err());
        assert!(!matches!(app.current_screen, CurrentScreen::Exiting));
    }

    #[test]
    fn esc_calls_the_sign_in_off_and_ends_the_block_that_waits_for_it() {
        use tokio::sync::mpsc::error::TryRecvError;
        let a = "### go\nrun ./b.http\n";
        let b = "### one\nGET http://h/1\n\n### two\nGET http://h/2\n";
        for (waiting, ends) in [("b.http#0", true), ("b.http#1", false)] {
            let mut app = app_over(&[("a.http", a), ("b.http", b)], "a.http#0");
            send_selected(&mut app).unwrap();
            let mut answers = asked_to_sign_in(&mut app, sign_in_page());
            app.sign_in.as_mut().unwrap().ask.request = waiting.into();
            assert!(step(&mut app, key(KeyCode::Esc)).is_empty());
            assert!(app.sign_in.is_none());
            assert_eq!(answers.try_recv(), Err(TryRecvError::Disconnected));
            assert_eq!(app.block_run.is_none(), ends, "{waiting}");
            if ends {
                assert_eq!(
                    status(&app),
                    "❌ 'go': 0 of 1 passed; go > one: the sign-in was cancelled"
                );
            }
        }
    }

    #[test]
    fn sign_in_keys_and_news_without_a_popup_do_nothing() {
        let mut app = app();
        assert!(sign_in(&mut app).is_empty());
        assert!(copy_sign_in_address(&mut app).is_empty());
        assert!(cancel_sign_in(&mut app).is_empty());
        on_ui_message(&mut app, UiMessage::SignIn(News::Note("late".into())));
        assert!(app.sign_in.is_none());
        assert_eq!(status(&app), "");
    }

    #[test]
    fn unlock_and_cancel_without_a_popup_do_nothing() {
        let mut app = app();
        assert!(unlock_key(&mut app).is_empty());
        assert!(cancel_unlock(&mut app).is_empty());
        assert_eq!(status(&app), "");
    }

    #[test]
    fn the_unlock_debug_output_leaves_out_the_passphrase() {
        let mut app = app();
        with_locked_key(&mut app, None);
        held(&mut app, false);
        type_text(&mut app, "s3cret");
        let shown = format!("{:?}", app.unlock);
        assert!(!shown.contains("s3cret"), "{shown}");
        assert!(shown.contains("me.p12"), "{shown}");
    }

    /// The app over a workspace of `files`, with the request `id` selected.
    fn app_over(files: &[(&str, &str)], id: &str) -> App<'static> {
        let files = files
            .iter()
            .map(|(p, t)| (p.to_string(), t.to_string()))
            .collect();
        let (root, _, errors) = crate::workspace::load("w", files);
        assert!(errors.is_empty());
        let mut app = App::new(root, vec![]);
        select_by_id(&mut app, id);
        app
    }

    fn send_selected(app: &mut App) -> Option<Effect> {
        let request = selected_request(app).unwrap();
        send_request(app, request)
    }

    fn select_by_id(app: &mut App, id: &str) {
        let (file, _) = id.rsplit_once('#').unwrap();
        app.expanded_folders.insert(file.into());
        let at = app.get_visible_nodes().iter().position(|n| n.id == id);
        app.selected_node_idx = at.unwrap();
        app.sync_ui_to_selected_node();
    }

    /// The URL and id the only request `effects` sends goes out with.
    fn goes_out(effects: Vec<Effect>) -> (String, String) {
        let Io::SendRequest(request, _) = only(without_history(effects)).io else {
            panic!("expected SendRequest");
        };
        (crate::sent_url::unmarked(&request.url), request.id.clone())
    }

    fn done(app: &mut App, id: &str, result: Result<ApiResponse, String>) -> Vec<Effect> {
        on_ui_message(app, UiMessage::RequestStarted(id.into()));
        on_ui_message(app, UiMessage::RequestCompleted(id.into(), result))
    }

    const LIB: &str = "@w = own\n\n### login\nPOST http://h/login\n\n### me\nGET http://h/{{w}}/{{u}}\n\n> {% client.test('t', () => {}) %}\n";

    #[test]
    fn a_run_block_sends_its_requests_one_by_one_and_shows_the_last() {
        let a = "import ./b.http\n@u = ada\n\n### go\nrun #login\nrun #nope\nrun #me\nrun #login\n";
        let mut app = app_over(&[("a.http", a), ("b.http", LIB)], "a.http#0");
        let first = send_selected(&mut app).into_iter().collect();
        assert_eq!(
            goes_out(first),
            ("http://h/login".into(), "b.http#0".into())
        );
        assert!(app.is_loading && app.loading_requests.contains("a.http#0"));

        assert!(send_selected(&mut app).is_none(), "one block at a time");
        assert!(status(&app).contains("still being sent"));

        assert!(done(&mut app, "x#0", Err("other".into())).is_empty());
        let next = done(&mut app, "b.http#0", Ok(response("one", &[])));
        assert_eq!(
            goes_out(next),
            ("http://h/own/ada".into(), "b.http#1".into())
        );
        assert_eq!(app.active_response.as_ref().unwrap().body, "one");

        let handled = without_history(done(&mut app, "b.http#1", Ok(response("two", &[]))));
        assert!(matches!(only(handled).io, Io::RunHandlers { .. }));
        assert_eq!(app.active_response.as_ref().unwrap().body, "two");
        let failed = HandlerOutcome {
            changes: vec![],
            tests: vec![],
            logs: vec![],
            error: Some("boom".into()),
        };
        let last = on_ui_message(&mut app, UiMessage::HandlersRan("b.http#1".into(), failed));
        assert_eq!(goes_out(last).1, "b.http#0");
        assert!(app.handler_results.contains_key("a.http#0"));

        assert!(without_history(done(&mut app, "b.http#0", Ok(response("end", &[])))).is_empty());
        assert_eq!(app.active_response.as_ref().unwrap().body, "end");
        assert!(
            !app.handler_results.contains_key("a.http#0"),
            "the last has no handler"
        );
        assert_eq!(app.responses["a.http#0"].body, "end");
        assert_eq!(
            status(&app),
            "❌ 'go': 2 of 4 passed; go: run #nope: no request of that name in ./b.http"
        );
        assert!(app.block_run.is_none() && !app.is_loading && app.loading_requests.is_empty());
    }

    #[test]
    fn a_request_of_a_block_that_fails_or_can_not_go_out_leaves_the_rest_to_go() {
        let a = "### go\nrun ./b.http\n";
        let b = "### one\nGET http://h/1\n\n### two\nGET http://h/{{gone.response.body.*}}\n\n### three\n< {% 1 %}\nGET http://h/3\n\n### four\n< {% 1 %}\nGET http://h/{{gone.response.body.*}}\n";
        let mut app = app_over(&[("a.http", a), ("b.http", b)], "a.http#0");
        send_selected(&mut app).unwrap();
        // Looking elsewhere: the block goes on, and its entry shows it when chosen again.
        select_by_id(&mut app, "b.http#1");
        let scripted = done(&mut app, "b.http#0", Err("refused".into()));
        let Io::RunPreRequest { pending, .. } = only(scripted).io else {
            panic!("expected RunPreRequest");
        };
        assert_eq!(pending.request.id, "b.http#2");
        let mut copied = pending.clone();
        copied.purpose = Purpose::CopyFilled;
        copied.in_block = false;
        on_ui_message(
            &mut app,
            UiMessage::PreRequestRan(copied, Err("no copy".into())),
        );
        assert!(
            app.block_run.as_ref().unwrap().waits_for("b.http#2"),
            "a copy is no step"
        );
        let four = on_ui_message(
            &mut app,
            UiMessage::PreRequestRan(pending, Err("boom".into())),
        );
        let Io::RunPreRequest { pending, .. } = only(four).io else {
            panic!("expected RunPreRequest");
        };
        let ran = Ok(prerequest::Outcome::none());
        assert!(on_ui_message(&mut app, UiMessage::PreRequestRan(pending, ran)).is_empty());
        assert_eq!(status(&app), "❌ 'go': 0 of 4 passed; go > one: refused");
        assert!(app.block_run.is_none() && app.loading_requests.is_empty());
    }

    /// What the pre-request scripts of the request `effects` sends did, run as the worker
    /// runs them.
    fn scripts_ran(app: &mut App, effects: Vec<Effect>) -> Vec<Effect> {
        let Io::RunPreRequest {
            pending,
            seen,
            globals,
        } = only(effects).io
        else {
            panic!("expected RunPreRequest");
        };
        let none = |_: &str| Err(String::new());
        let ran = prerequest::run_all(&pending.request.pre_request, &none, &seen, &globals);
        on_ui_message(app, UiMessage::PreRequestRan(pending, Ok(ran)))
    }

    #[test]
    fn a_list_goes_out_value_by_value_and_the_status_line_counts() {
        let a = "### add\n< {%\n request.variables.set('ids', [7, 8, 9]);\n client.global.set('runs', request.iteration());\n%}\nGET http://h/{{ids}}\n";
        let mut app = app_over(&[("a.http", a)], "a.http#0");
        let first = send_selected(&mut app).into_iter().collect();
        let first = without_globals(scripts_ran(&mut app, first));
        assert_eq!(goes_out(first).0, "http://h/7");
        let scope = handler_scope(&app, "a.http#0");
        assert_eq!(scope.sent.iteration, Some(0));
        assert_eq!(scope.sent.templates, [7]);

        assert!(send_selected(&mut app).is_none(), "one list at a time");
        assert_eq!(
            status(&app),
            "❗ 'add' is still being sent: wait for it to finish."
        );

        let second = without_history(done(&mut app, "a.http#0", Ok(response("one", &[]))));
        let second = without_globals(scripts_ran(&mut app, second));
        assert_eq!(goes_out(second).0, "http://h/8");
        assert_eq!(app.globals["runs"], "1", "scripts run before each send");
        assert_eq!(handler_scope(&app, "a.http#0").sent.iteration, Some(1));

        let third = done(&mut app, "a.http#0", Err("refused".into()));
        let third = without_globals(scripts_ran(&mut app, third));
        assert_eq!(goes_out(third).0, "http://h/9");
        assert!(without_history(done(&mut app, "a.http#0", Ok(response("end", &[])))).is_empty());
        assert_eq!(app.active_response.as_ref().unwrap().body, "end");
        assert_eq!(
            status(&app),
            "❌ 'add': 2 of 3 passed; add (2 of 3): refused"
        );
        assert!(app.block_run.is_none() && !app.is_loading && app.loading_requests.is_empty());
    }

    fn without_globals(effects: Vec<Effect>) -> Vec<Effect> {
        let other = |effect: &Effect| !matches!(effect.io, Io::SaveGlobals);
        effects.into_iter().filter(other).collect()
    }

    #[test]
    fn a_list_in_a_block_goes_out_whole_and_one_outside_it_waits() {
        let a = "### go\nrun ./b.http\n\n### alone\nGET http://h/alone/{{ids}}\n\n### plain\nGET http://h/plain\n";
        let b = "### each\nGET http://h/{{ids}}\n\n### then\nGET http://h/then\n";
        let mut app = app_over(&[("a.http", a), ("b.http", b)], "a.http#0");
        app.globals
            .insert("ids".into(), serde_json::json!(["x", "y"]));
        let first = send_selected(&mut app).into_iter().collect();
        assert_eq!(goes_out(first).0, "http://h/x");

        select_by_id(&mut app, "a.http#1");
        assert!(send_selected(&mut app).is_none());
        assert_eq!(
            status(&app),
            "❌ Not sent: it goes out once per value of a list, and 'go' is still being sent"
        );
        select_by_id(&mut app, "a.http#2");
        assert!(send_selected(&mut app).is_some(), "one send is no list");

        let second = done(&mut app, "b.http#0", Ok(response("one", &[])));
        assert_eq!(goes_out(second).0, "http://h/y");
        let then = done(&mut app, "b.http#0", Ok(response("two", &[])));
        assert_eq!(goes_out(then).0, "http://h/then");
        let _ = done(&mut app, "b.http#1", Ok(response("end", &[])));
        assert_eq!(status(&app), "✅ 'go': 3 of 3 passed");
    }

    #[test]
    fn lists_that_do_not_pair_up_send_nothing() {
        let a = "### add\nGET http://h/{{$.a}}/{{$.b}}\n";
        let mut app = app_over(&[("a.http", a)], "a.http#0");
        app.globals.insert("a".into(), serde_json::json!([1, 2]));
        app.globals.insert("b".into(), serde_json::json!([1]));
        assert!(send_selected(&mut app).is_none());
        assert_eq!(
            status(&app),
            "❌ Not sent: lists used together must be the same length: {{$.a}} has 2 values, {{$.b}} has 1 value"
        );
        assert!(app.block_run.is_none() && app.sent.is_empty());
    }

    #[test]
    fn a_copy_takes_the_first_value_and_says_so() {
        let a = "### add\nGET http://h/{{ids}}\n";
        let mut app = app_over(&[("a.http", a)], "a.http#0");
        app.globals.insert("ids".into(), serde_json::json!([7, 8]));
        let copied = only(copy_as_curl(&mut app, Values::Filled));
        let Io::CopyFilledCurl { request, .. } = copied.io else {
            panic!("expected CopyFilledCurl");
        };
        assert_eq!(crate::sent_url::unmarked(&request.url), "http://h/7");
        assert!(app.block_run.is_none() && app.sent.is_empty());
        assert_eq!(
            copied_filled(Some(2)),
            "📋 Copied as curl for value 1 of 2 with values filled in: it may hold secrets."
        );
        assert_eq!(
            copied_filled(None),
            "📋 Copied as curl with values filled in: it may hold secrets."
        );
    }

    #[test]
    fn a_passphrase_not_given_ends_the_block_that_needs_it_and_no_other() {
        let a = "### go\nrun ./b.http\n";
        let b = "### one\nGET http://h/1\n\n### two\nGET http://h/2\n";
        for (held, ends) in [("b.http#0", true), ("b.http#1", false)] {
            let mut app = app_over(&[("a.http", a), ("b.http", b)], "a.http#0");
            send_selected(&mut app).unwrap();
            app.unlock = Some(Unlock {
                request: Box::new(tree_request(&app, held)),
                lock: lock(false),
                passphrase: Default::default(),
                env: None,
            });
            assert!(cancel_unlock(&mut app).is_empty());
            assert_eq!(app.block_run.is_none(), ends, "{held}");
            assert_eq!(app.loading_requests.contains("a.http#0"), !ends);
            assert!(
                status(&app).starts_with("❌ Not sent: "),
                "{}",
                status(&app)
            );
        }
    }

    #[test]
    fn a_block_with_nothing_to_send_ends_at_once() {
        let mut app = app_over(&[("a.http", "run ./gone.http\n")], "a.http#0");
        assert!(send_selected(&mut app).is_none());
        assert!(
            status(&app).starts_with("❌ 'run ./gone.http': 0 of 1 passed; "),
            "{}",
            status(&app)
        );
        assert!(!app.is_loading);
    }

    #[test]
    fn a_run_block_has_no_method_body_type_or_auth_to_change() {
        let mut app = app_over(&[("a.http", "run ./gone.http\n")], "a.http#0");
        let asks: [fn(&mut App); 3] = [
            |app| assert!(cycle_method(app).is_empty()),
            |app| assert!(cycle_body_type(app).is_empty()),
            open_auth_form,
        ];
        for ask in asks {
            app.status_message = None;
            ask(&mut app);
            assert_eq!(status(&app), ONLY_RUNS);
        }
        assert_eq!(app.set_folder_auth("a.http", Some("Bearer t")), 0);
        // Nor does a block hide the auth the requests beside it share.
        let mixed = "run ./gone.http\n\n### x\nGET /\nAuthorization: Bearer t\n";
        let app = app_over(&[("a.http", mixed)], "a.http#0");
        assert_eq!(app.folder_auth("a.http").as_deref(), Some("Bearer t"));
        let block = tree_request(&app, "a.http#0");
        assert_eq!(
            (block.method, block.body.body_type),
            (HttpMethod::RUN, BodyType::RawText)
        );
    }
}
