use std::collections::{BTreeMap, HashMap, HashSet};

use crate::auth;
use crate::compare::{Comparison, Hidden};
use crate::cookies::CookieJar;
use crate::handler::{HandlerOutcome, Scope};
use crate::history::{HistoryEntry, HistoryKey};
use crate::models::{
    ApiRequest, ApiResponse, Collection, CollectionItem, Environment, Folder, Handler, HttpMethod,
};
use crate::prerequest::{Outcome, Seen};
use crate::response_viewer::ResponseViewer;
use crate::value_lists::{Sent, Variables};
use crate::vim::Vim;
use tui_input::Input;
use tui_textarea::TextArea;

// A helper enum to figure out what type of row we are rendering
pub enum NodeType {
    Folder { expanded: bool },
    // Boxed: ApiRequest is ~256 bytes, while Folder is one bool.
    Request(Box<ApiRequest>),
}

/// A request's past responses, shown in the history popup.
#[derive(Debug, Clone, PartialEq)]
pub struct HistoryList {
    /// The request they are of.
    pub key: HistoryKey,
    /// Newest first; never empty.
    pub entries: Vec<HistoryEntry>,
    pub selected: usize,
}

/// What the auth popup sets auth on.
#[derive(Debug, Clone, PartialEq)]
pub enum AuthTarget {
    /// The request in the editors: its headers editor gets the line, saved with the rest.
    Request,
    /// Every request in the folder `id`, nested ones included, saved at once.
    Folder { id: String, name: String },
}

/// The auth popup: the kind chosen, the kind's fields, and the row with the cursor (row 0
/// is the kind, row `n` the field `n - 1`).
#[derive(Debug, Clone)]
pub struct AuthForm {
    pub target: AuthTarget,
    pub kind: auth::Kind,
    pub fields: Vec<Input>,
    pub row: usize,
    /// The active environment's auth config ids, to show and to fill an OAuth2 id.
    pub configs: Vec<String>,
}

impl AuthForm {
    /// The field with the cursor, if the cursor is on a field.
    pub fn field_mut(&mut self) -> Option<&mut Input> {
        let at = self.row.checked_sub(1)?;
        self.fields.get_mut(at)
    }

    /// Switches to `kind`, with its fields empty except an OAuth2 config id, which starts
    /// as the environment's first config.
    pub fn set_kind(&mut self, kind: auth::Kind) {
        let defaults = match kind {
            auth::Kind::OAuth2 => self.configs.iter().take(1).cloned().collect(),
            _ => vec![],
        };
        *self = AuthForm {
            kind,
            fields: fields(kind, &defaults),
            ..self.clone()
        };
    }

    /// The auth the form describes.
    pub fn auth(&self) -> auth::Auth {
        let values: Vec<String> = self.fields.iter().map(|f| f.value().to_string()).collect();
        self.kind.auth(&values)
    }
}

/// An input per field of `kind`, holding `values` in order (empty past their end).
pub fn fields(kind: auth::Kind, values: &[String]) -> Vec<Input> {
    (0..kind.fields().len())
        .map(|i| Input::default().with_value(values.get(i).cloned().unwrap_or_default()))
        .collect()
}

/// A node to delete once the user confirms: its id, and what it is in words for the prompt
/// and the status line, such as `folder "Users" and the 3 items in it`.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingDelete {
    pub id: String,
    pub what: String,
}

// Represents one visible line in the sidebar
pub struct VisibleNode {
    pub id: String,
    pub name: String,
    pub depth: usize, // How many spaces to indent
    pub node_type: NodeType,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Sidebar,
    UrlBar,
    /// The query parameters, one `name=value` line each, kept in step with the URL.
    ParamsEditor,
    HeadersEditor,
    BodyEditor,
    /// The response pane, where keys move and fold the JSON tree.
    Response,
}

pub enum CurrentScreen {
    Sidebar,
    Exiting,
}

/// What to do with a request once its pre-request scripts have run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    Send,
    /// Copy it as a curl command with its values filled in (`Y`).
    CopyFilled,
}

/// A request waiting on its pre-request scripts, as the editors showed it, with the
/// environment it goes out under and what to do with it then.
#[derive(Debug, Clone)]
pub struct Pending {
    pub request: Box<ApiRequest>,
    pub env: Option<Environment>,
    pub purpose: Purpose,
    /// Which send of a list this is, from 0; 0 too when it uses none.
    pub at: usize,
    /// Whether [`App::block_run`] sends it and waits for it.
    pub in_block: bool,
    /// The request as the tree or the editors hold it, before its paths were taken from the
    /// working directory: what the later sends of a list start from.
    pub written: Box<ApiRequest>,
}

/// Messages sent from the TUI to the background HTTP worker
pub enum WorkMessage {
    /// The jar is a snapshot: the worker only reads it, and the UI thread
    /// stores the response's cookies, so two requests in flight can't lose updates. The
    /// scope, a snapshot too, is what its handlers watching a stream run with.
    RunRequest(Box<ApiRequest>, Option<Environment>, CookieJar, Scope),
    /// Run the response handlers of request `id` for its `response`, with `scope`, a
    /// snapshot as for the jar.
    RunHandlers {
        id: String,
        handlers: Vec<Handler>,
        response: Box<ApiResponse>,
        scope: Scope,
    },
    /// Run `pending`'s pre-request scripts, which see it as `seen`, from `globals`.
    PreRequest {
        pending: Pending,
        seen: Box<Seen>,
        globals: Variables,
    },
    /// Open the WebSocket `request` asks for under `env` and hold it open, as its send
    /// numbered `serial`; an open socket of the same request closes.
    OpenSocket {
        serial: u64,
        request: Box<ApiRequest>,
        env: Option<Environment>,
    },
    /// Do what the user asks of request `id`'s socket, if it is still its send `serial`.
    SocketCommand {
        id: String,
        serial: u64,
        command: crate::live_socket::Command,
    },
    /// Stop reading request `id`'s stream, if it is still its send `serial`.
    StopStream { id: String, serial: u64 },
}

/// Messages sent from the background HTTP worker back to the TUI
pub enum UiMessage {
    RequestStarted(String),
    RequestCompleted(String, Result<ApiResponse, String>),
    /// What request `id`'s response handlers did.
    HandlersRan(String, HandlerOutcome),
    /// What `pending`'s pre-request scripts did, with its body's `<@` files read in; or
    /// why one of those files could not be read.
    PreRequestRan(Pending, Result<Outcome, String>),
    /// News of a sign-in a request waits for.
    SignIn(crate::sign_in::News),
    /// Something an agent did through the window.
    Agent(crate::remote::Event),
    /// News of request `id`'s send `serial`, while it is held open.
    Live {
        id: String,
        serial: u64,
        news: LiveNews,
    },
}

/// What came of a send that is held open.
pub enum LiveNews {
    /// On its socket.
    Socket(crate::live_socket::Happened),
    /// In its streamed response.
    Stream(crate::engine::Streamed),
}

/// The sidebar's request search: the query typed so far and the row selected before it
/// opened, to return to on cancel.
#[derive(Debug, Clone, Default)]
pub struct TreeSearch {
    pub query: Input,
    pub previous: usize,
}

/// A send held until its environment's client certificate key is unlocked: the lock, the
/// passphrase typed so far, and the request with the environment it goes out under.
#[derive(Clone)]
pub struct Unlock {
    pub lock: crate::client_cert::Lock,
    pub passphrase: Input,
    pub request: Box<ApiRequest>,
    pub env: Option<Environment>,
}

/// Leaves out the passphrase typed so far, so no debug output shows it.
impl std::fmt::Debug for Unlock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Unlock")
            .field("lock", &self.lock)
            .field("request", &self.request.id)
            .finish_non_exhaustive()
    }
}

/// The sign-in popup: what is asked, the address pasted so far, and why the last one
/// wasn't it.
pub struct SignIn {
    pub ask: crate::sign_in::Ask,
    pub pasted: Input,
    pub note: Option<String>,
}

/// The help overlay for the place it was opened from, with its scroll offset.
#[derive(Debug, Clone, PartialEq)]
pub struct HelpView {
    pub layers: Vec<crate::keymap::Context>,
    pub scroll: u16,
}

pub struct App<'a> {
    pub current_screen: CurrentScreen,
    pub focus: Focus,
    pub url_input: Input,
    pub params_input: TextArea<'a>,
    pub headers_input: TextArea<'a>,
    pub body_input: TextArea<'a>,
    pub active_response: Option<ApiResponse>,
    pub is_loading: bool,
    pub status_message: Option<String>,
    pub response_viewer: ResponseViewer,

    // --- Concurrent Request Tracking ---
    pub active_request_id: Option<String>,
    pub loading_requests: HashSet<String>,
    pub responses: HashMap<String, ApiResponse>,
    /// Each WebSocket request's latest send from the app, open or ended.
    pub sockets: HashMap<String, crate::live_socket::Session>,
    /// Each request's stream while the app reads it.
    pub streams: HashMap<String, crate::live_stream::Reading>,
    /// The number of the app's latest WebSocket send, to tell sends apart.
    pub socket_serial: u64,
    /// The line a message to the shown WebSocket is typed on, while it is open.
    pub message_line: Option<Input>,

    // --- Environment State ---
    pub environments: Vec<Environment>,
    pub active_env_idx: Option<usize>, // None means "No Environment"

    // --- Popup State ---
    pub env_popup_open: bool,
    pub env_popup_selected_idx: usize,

    pub rename_popup_open: bool,
    pub rename_input: Input,

    /// A delete asked for in the sidebar and waiting for the user to confirm it.
    pub pending_delete: Option<PendingDelete>,

    /// Saving the shown response to a file, while its popup is open.
    pub save_form: Option<crate::save_response::SaveForm>,

    /// The key help, when open; it takes every key until closed.
    pub help: Option<HelpView>,

    /// The sidebar's request search, while it is open: the sidebar shows only what it finds.
    pub tree_search: Option<TreeSearch>,

    /// What each key does: the built-in keys, with the user's own from their settings.
    pub keymap: crate::keymap::Keymap,

    /// The history popup: a request's past responses, newest first.
    pub history_list: Option<HistoryList>,
    /// Two of those responses side by side, over the history popup.
    pub comparison: Option<Comparison>,
    /// The fields hidden from each request's comparisons, until the app quits.
    pub hidden_fields: HashMap<HistoryKey, Hidden>,

    /// The auth popup, when open.
    pub auth_form: Option<AuthForm>,
    /// The colours the UI is drawn in, chosen at startup.
    pub theme: crate::theme::Theme,

    // --- Tree State ---
    pub root_collection: Collection,
    pub expanded_folders: HashSet<String>, // Stores IDs of open Folders
    pub selected_node_idx: usize,          // Replaces selected_request_idx

    // --- New Environment Popup State ---
    pub new_env_popup_open: bool,
    pub new_env_input: Input,

    // --- Environment Variable Editor State ---
    pub env_var_popup_open: bool,
    pub env_var_input: tui_textarea::TextArea<'a>,

    // --- Import Popup State ---
    pub import_popup_open: bool,
    pub import_input: tui_textarea::TextArea<'a>,

    // --- Cookie Jar State ---
    pub cookie_popup_open: bool,
    pub cookie_input: tui_textarea::TextArea<'a>,
    pub cookie_jar: CookieJar,
    /// Variables scripts and response handlers set with `client.global.set`, saved for the
    /// project after each change and read back at startup, as JetBrains keeps them.
    pub globals: Variables,
    /// The globals popup, when open.
    pub globals_view: Option<crate::globals::GlobalsView>,
    /// The key passphrase popup, when a send waits for one.
    pub unlock: Option<Unlock>,
    /// The sign-in popup, while a request waits for the user to sign in.
    pub sign_in: Option<SignIn>,
    /// What each request's response handlers did on its latest response, by request id.
    pub handler_results: HashMap<String, HandlerOutcome>,
    /// What each request's pre-request scripts logged for the send in flight, by request
    /// id: shown with its response, ahead of its handlers' lines.
    pub pre_request_logs: HashMap<String, Vec<String>>,
    /// Where each request in flight saves its response (its `>>` line, filled in as it
    /// was sent), by request id.
    /// What each request's latest send was, for its handlers to read.
    pub sent: HashMap<String, Sent>,
    pub pending_saves: HashMap<String, crate::models::SaveTo>,
    /// The `run` block being sent, one request at a time.
    pub block_run: Option<crate::block_run::BlockRun>,
    /// Unix seconds, set by the shell before each key or worker message: the core reads no
    /// clock, so cookie expiry is decided from this value.
    pub clock: i64,

    // --- Mouse ---
    /// Whether the app takes the mouse; off, the terminal selects text as usual.
    pub mouse: bool,
    /// Where the panes were last drawn, for finding what a click hits.
    pub areas: crate::mouse::Areas,
    /// The last click on a sidebar row, for telling a double click.
    pub last_click: crate::mouse::LastClick,

    // --- Zen Mode State ---
    pub zoom_editor_open: bool,

    // --- Vim State ---
    pub vim_emulation_active: bool,
    pub vim: Vim,
    /// The editor `vim` was last used in.
    pub vim_editor: Option<Focus>,
    /// Whether the status line has said that Vim's register can't reach the system clipboard.
    pub vim_clipboard_warned: bool,

    /// The agents driving the window from outside, for the status bar.
    pub agents: crate::remote::Agents,
}

impl<'a> App<'a> {
    /// Draws the UI in `theme`'s colours.
    pub fn set_theme(&mut self, theme: crate::theme::Theme) {
        self.response_viewer.set_theme(theme.clone());
        self.theme = theme;
    }

    pub fn new(root_collection: Collection, initial_envs: Vec<Environment>) -> Self {
        let mut app = Self {
            root_collection,
            expanded_folders: HashSet::new(),
            selected_node_idx: 0,
            current_screen: CurrentScreen::Sidebar,
            focus: Focus::Sidebar,
            url_input: Input::default(),
            params_input: tui_textarea::TextArea::default(),
            headers_input: tui_textarea::TextArea::default(),
            body_input: tui_textarea::TextArea::default(),
            active_response: None,
            is_loading: false,
            status_message: Some(
                "Ready. Tab moves between panes, F5 sends, F1 lists the keys, Ctrl+C quits."
                    .to_string(),
            ),
            response_viewer: ResponseViewer::new(),
            environments: initial_envs,
            active_env_idx: None,
            env_popup_open: false,
            env_popup_selected_idx: 0,
            rename_popup_open: false,
            rename_input: Input::default(),
            pending_delete: None,
            save_form: None,
            help: None,
            tree_search: None,
            keymap: crate::keymap::Keymap::default(),
            history_list: None,
            comparison: None,
            hidden_fields: HashMap::new(),
            auth_form: None,
            theme: crate::theme::Theme::default(),
            new_env_popup_open: false,
            new_env_input: Input::default(),
            env_var_popup_open: false,
            env_var_input: tui_textarea::TextArea::default(),

            import_popup_open: false,
            import_input: tui_textarea::TextArea::default(),

            cookie_popup_open: false,
            cookie_input: tui_textarea::TextArea::default(),
            cookie_jar: CookieJar::default(),
            clock: 0,

            mouse: true,
            areas: crate::mouse::Areas::default(),
            last_click: None,

            zoom_editor_open: false,

            active_request_id: None,
            loading_requests: HashSet::new(),
            sockets: HashMap::new(),
            socket_serial: 0,
            streams: HashMap::new(),
            message_line: None,
            responses: HashMap::new(),
            globals: BTreeMap::new(),
            globals_view: None,
            unlock: None,
            sign_in: None,
            handler_results: HashMap::new(),
            pre_request_logs: HashMap::new(),
            sent: HashMap::new(),
            pending_saves: HashMap::new(),
            block_run: None,

            vim_emulation_active: false,
            vim: Vim::default(), // Starts in Normal mode when enabled
            vim_editor: None,
            vim_clipboard_warned: false,
            agents: crate::remote::Agents::default(),
        };

        app.sync_ui_to_selected_node();

        app
    }

    /// Helper to pull data from the active tree node into the text editors
    pub fn sync_ui_to_selected_node(&mut self) {
        let nodes = self.get_visible_nodes();

        // Ensure our index is valid
        if let Some(active_node) = nodes.get(self.selected_node_idx) {
            self.active_request_id = Some(active_node.id.clone());
            self.is_loading = self.loading_requests.contains(&active_node.id);
            self.active_response = self.responses.get(&active_node.id).cloned();

            // We only update text areas if the user is highlighting a Request
            if let NodeType::Request(req) = &active_node.node_type {
                self.url_input = tui_input::Input::default().with_value(req.url.clone());
                self.params_input = tui_textarea::TextArea::new(crate::query::lines(&req.url));

                let header_lines: Vec<String> = req
                    .headers
                    .iter()
                    .map(|(k, v)| format!("{}: {}", k, v))
                    .collect();
                self.headers_input = tui_textarea::TextArea::new(header_lines);

                let body_text = req.body.content.clone().unwrap_or_default();
                self.body_input =
                    tui_textarea::TextArea::new(body_text.lines().map(String::from).collect());
            } else {
                // If they highligh a folder, we can clear the inputs to avoid confusion
                self.url_input = tui_input::Input::default();
                self.params_input = tui_textarea::TextArea::default();
                self.headers_input = tui_textarea::TextArea::default();
                self.body_input = tui_textarea::TextArea::default();
            }
        }
    }

    /// The sidebar's rows: what the open search finds, else the tree with its open folders.
    pub fn get_visible_nodes(&self) -> Vec<VisibleNode> {
        if let Some(query) = self.search_query() {
            return crate::tree_search::found(&self.root_collection.items, query);
        }
        let mut result = Vec::new();
        Self::flatten_items(
            &self.root_collection.items,
            &self.expanded_folders,
            0,
            &mut result,
        );
        result
    }

    /// The open search's query, if it has any words: an empty one shows the whole tree.
    pub fn search_query(&self) -> Option<&str> {
        let query = self.tree_search.as_ref()?.query.value();
        (!query.trim().is_empty()).then_some(query)
    }

    fn flatten_items(
        items: &[CollectionItem],
        expanded: &HashSet<String>,
        depth: usize,
        result: &mut Vec<VisibleNode>,
    ) {
        for item in items {
            match item {
                CollectionItem::Folder(f) => {
                    let is_expanded = expanded.contains(&f.id);
                    result.push(VisibleNode {
                        id: f.id.clone(),
                        name: f.name.clone(),
                        depth,
                        node_type: NodeType::Folder {
                            expanded: is_expanded,
                        },
                    });

                    // If it's open, recursively add its children right below it!
                    if is_expanded {
                        Self::flatten_items(&f.items, expanded, depth + 1, result);
                    }
                }
                CollectionItem::Request(r) => {
                    result.push(VisibleNode {
                        id: r.id.clone(),
                        name: r.name.clone(),
                        depth,
                        node_type: NodeType::Request(Box::new(r.clone())),
                    });
                }
            }
        }
    }

    /// Intelligently adds a new item (request or folder) to the tree based on cursor position
    pub fn add_item_to_tree(&mut self, new_item: CollectionItem) {
        let nodes = self.get_visible_nodes();

        if let Some(active_node) = nodes.get(self.selected_node_idx) {
            match &active_node.node_type {
                NodeType::Folder { expanded: true } => {
                    Self::insert_item_into_folder(
                        &mut self.root_collection.items,
                        &active_node.id,
                        new_item,
                    );
                }
                _ => {
                    Self::insert_sibling_after(
                        &mut self.root_collection.items,
                        &active_node.id,
                        new_item,
                    );
                }
            }
        } else {
            self.root_collection.items.push(new_item);
        }
    }

    /// Intelligently adds a new request to the tree based on cursor position
    pub fn add_new_request(&mut self, mut new_req: ApiRequest) {
        let id = new_req.id.clone();
        self.add_item_to_tree(CollectionItem::Request(new_req.clone()));
        // A request made in a folder whose requests share an auth sends it too, so folder
        // auth (written into each request) holds for requests added later.
        if let Some(value) = self.parent_auth(&id) {
            auth::set_header(&mut new_req.headers, Some(value));
            self.update_request_in_tree(&new_req);
        }
    }

    /// The `Authorization` the requests in the folder holding node `id` share, besides it.
    fn parent_auth(&self, id: &str) -> Option<String> {
        let folder = parent_folder(&self.root_collection.items, id)?;
        let others = requests_in(&folder.items)
            .into_iter()
            .filter(|r| r.id != id);
        auth::shared(others.map(|r| auth::header_of(&r.headers)))
    }

    /// The `Authorization` every request in folder `id` shares, nested ones included.
    pub fn folder_auth(&self, id: &str) -> Option<String> {
        match find(&self.root_collection.items, id) {
            Some(CollectionItem::Folder(f)) => auth::shared(
                requests_in(&f.items)
                    .into_iter()
                    .map(|r| auth::header_of(&r.headers)),
            ),
            _ => None,
        }
    }

    /// Sets every request in folder `id`, nested ones included, to send `value` as its
    /// `Authorization`; how many requests that was.
    pub fn set_folder_auth(&mut self, id: &str, value: Option<&str>) -> usize {
        let is_folder = |i: &CollectionItem| matches!(i, CollectionItem::Folder(f) if f.id == id);
        match find_mut(&mut self.root_collection.items, &is_folder) {
            Some(CollectionItem::Folder(f)) => set_auth_in(&mut f.items, value),
            _ => 0,
        }
    }

    pub fn add_new_folder(&mut self, new_folder: Folder) {
        self.add_item_to_tree(CollectionItem::Folder(new_folder));
    }

    /// Adds `new_item` at the end of the folder whose id is `target_folder_id`; true if found.
    fn insert_item_into_folder(
        items: &mut [CollectionItem],
        target_folder_id: &str,
        new_item: CollectionItem,
    ) -> bool {
        let is_target =
            |i: &CollectionItem| matches!(i, CollectionItem::Folder(f) if f.id == target_folder_id);
        match find_mut(items, &is_target) {
            Some(CollectionItem::Folder(f)) => {
                f.items.push(new_item);
                true
            }
            _ => false,
        }
    }

    /// Recursively finds a request in the tree and updates it
    pub fn update_request_in_tree(&mut self, updated_req: &ApiRequest) {
        Self::update_recursive(&mut self.root_collection.items, updated_req);
    }

    /// Replaces the request whose id is `updated_req.id`; true if found. Folders are only
    /// searched through, never replaced, even one with the same id.
    fn update_recursive(items: &mut [CollectionItem], updated_req: &ApiRequest) -> bool {
        let is_target =
            |i: &CollectionItem| matches!(i, CollectionItem::Request(r) if r.id == updated_req.id);
        find_mut(items, &is_target)
            .map(|item| *item = CollectionItem::Request(updated_req.clone()))
            .is_some()
    }

    /// Recursively finds and deletes a node (Folder or Request)
    pub fn delete_node(&mut self, target_id: &str) {
        Self::delete_recursive(&mut self.root_collection.items, target_id);
    }

    /// Removes the node whose id is `target_id`; true if found.
    fn delete_recursive(items: &mut Vec<CollectionItem>, target_id: &str) -> bool {
        find_parent_mut(items, target_id)
            .map(|(list, pos)| list.remove(pos))
            .is_some()
    }

    /// How many requests and folders are inside the node `id`, at any depth: zero for a
    /// request, an empty folder, or an id not in the tree.
    pub fn items_inside(&self, id: &str) -> usize {
        match find(&self.root_collection.items, id) {
            Some(CollectionItem::Folder(folder)) => count_items(&folder.items),
            _ => 0,
        }
    }

    pub fn rename_node(&mut self, target_id: &str, new_name: &str) {
        Self::rename_recursive(&mut self.root_collection.items, target_id, new_name);
    }

    /// Renames the first node, depth first, whose id is `target_id`; true if found.
    ///
    /// Commit 6797fab called its rewrite of this an optimization, but taking
    /// `&mut [_]` instead of `&mut Vec<_>` and moving the folder-id check into a
    /// match guard do not change the compiled work. The pre-6797fab version is
    /// kept in the tests as `spec_rename_recursive` and checked equal on random trees.
    fn rename_recursive(items: &mut [CollectionItem], target_id: &str, new_name: &str) -> bool {
        find_mut(items, &|i| item_id(i) == target_id)
            .map(|item| set_name(item, new_name))
            .is_some()
    }

    /// Inserts `new_item` right after the node whose id is `target_id`, in the same list;
    /// true if found.
    fn insert_sibling_after(
        items: &mut Vec<CollectionItem>,
        target_id: &str,
        new_item: CollectionItem,
    ) -> bool {
        find_parent_mut(items, target_id)
            .map(|(list, pos)| list.insert(pos + 1, new_item))
            .is_some()
    }
}

/// The requests in `items` and in every folder among them, in display order, without `run`
/// blocks: those have no auth of their own to share.
fn requests_in(items: &[CollectionItem]) -> Vec<&ApiRequest> {
    items
        .iter()
        .flat_map(|item| match item {
            CollectionItem::Request(r) if r.method == HttpMethod::RUN => vec![],
            CollectionItem::Request(r) => vec![r],
            CollectionItem::Folder(f) => requests_in(&f.items),
        })
        .collect()
}

/// Sets every request in `items`, nested ones included, to send `value` as its
/// `Authorization`; how many there were.
fn set_auth_in(items: &mut [CollectionItem], value: Option<&str>) -> usize {
    items
        .iter_mut()
        .map(|item| match item {
            // A run block sends other files' requests, with their own auth.
            CollectionItem::Request(r) if r.method == HttpMethod::RUN => 0,
            CollectionItem::Request(r) => {
                auth::set_header(&mut r.headers, value.map(str::to_string));
                1
            }
            CollectionItem::Folder(f) => set_auth_in(&mut f.items, value),
        })
        .sum()
}

/// The folder that holds the node `id` directly, if a folder does.
fn parent_folder<'a>(items: &'a [CollectionItem], id: &str) -> Option<&'a Folder> {
    items.iter().find_map(|item| match item {
        CollectionItem::Folder(f) if f.items.iter().any(|i| item_id(i) == id) => Some(f),
        CollectionItem::Folder(f) => parent_folder(&f.items, id),
        CollectionItem::Request(_) => None,
    })
}

fn item_id(item: &CollectionItem) -> &str {
    match item {
        CollectionItem::Request(r) => &r.id,
        CollectionItem::Folder(f) => &f.id,
    }
}

fn set_name(item: &mut CollectionItem, name: &str) {
    match item {
        CollectionItem::Request(r) => r.name = name.to_string(),
        CollectionItem::Folder(f) => f.name = name.to_string(),
    }
}

/// The node whose id is `id`, searching each node before its children.
fn find<'a>(items: &'a [CollectionItem], id: &str) -> Option<&'a CollectionItem> {
    items.iter().find_map(|item| match item {
        _ if item_id(item) == id => Some(item),
        CollectionItem::Folder(folder) => find(&folder.items, id),
        CollectionItem::Request(_) => None,
    })
}

/// The requests and folders in `items`, and in every folder among them.
fn count_items(items: &[CollectionItem]) -> usize {
    items
        .iter()
        .map(|item| match item {
            CollectionItem::Folder(folder) => 1 + count_items(&folder.items),
            CollectionItem::Request(_) => 1,
        })
        .sum()
}

/// The first node, in display order (each node before its children), that `is_target`
/// accepts. Every tree edit that changes a node in place finds it here.
fn find_mut<'a>(
    items: &'a mut [CollectionItem],
    is_target: &impl Fn(&CollectionItem) -> bool,
) -> Option<&'a mut CollectionItem> {
    for item in items.iter_mut() {
        if is_target(item) {
            return Some(item);
        }
        if let CollectionItem::Folder(f) = item
            && let Some(found) = find_mut(&mut f.items, is_target)
        {
            return Some(found);
        }
    }
    None
}

/// The list holding the node whose id is `target_id`, and its position there. Each list is
/// searched before the folders in it. Every tree edit that adds or removes a node next to
/// another finds the place here.
fn find_parent_mut<'a>(
    items: &'a mut Vec<CollectionItem>,
    target_id: &str,
) -> Option<(&'a mut Vec<CollectionItem>, usize)> {
    if let Some(pos) = items.iter().position(|i| item_id(i) == target_id) {
        return Some((items, pos));
    }
    for item in items.iter_mut() {
        if let CollectionItem::Folder(f) = item
            && let Some(found) = find_parent_mut(&mut f.items, target_id)
        {
            return Some(found);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{BodyType, HttpMethod, RequestBody};
    use proptest::prelude::*;

    fn sample_request(id: &str, name: &str) -> ApiRequest {
        ApiRequest {
            in_place: Default::default(),
            imports: vec![],
            id: id.to_string(),
            name: name.to_string(),
            url: "https://example.com".to_string(),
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
        }
    }

    fn sample_folder(id: &str, name: &str) -> Folder {
        Folder {
            id: id.to_string(),
            name: name.to_string(),
            items: Vec::new(),
        }
    }

    #[test]
    fn test_add_new_folder_to_empty_tree() {
        let root = Collection {
            id: "root".to_string(),
            name: "Root".to_string(),
            description: None,
            items: Vec::new(),
        };
        let mut app = App::new(root, Vec::new());
        assert_eq!(app.root_collection.items.len(), 0);

        let folder = sample_folder("f1", "Folder 1");
        app.add_new_folder(folder);

        assert_eq!(app.root_collection.items.len(), 1);
        match &app.root_collection.items[0] {
            CollectionItem::Folder(f) => assert_eq!(f.name, "Folder 1"),
            _ => panic!("Expected folder"),
        }
    }

    #[test]
    fn test_add_new_folder_inside_expanded_folder() {
        let parent_folder = sample_folder("p1", "Parent");
        let root = Collection {
            id: "root".to_string(),
            name: "Root".to_string(),
            description: None,
            items: vec![CollectionItem::Folder(parent_folder)],
        };
        let mut app = App::new(root, Vec::new());
        app.expanded_folders.insert("p1".to_string());
        app.selected_node_idx = 0;

        let child_folder = sample_folder("c1", "Child");
        app.add_new_folder(child_folder);

        match &app.root_collection.items[0] {
            CollectionItem::Folder(parent) => {
                assert_eq!(parent.items.len(), 1);
                match &parent.items[0] {
                    CollectionItem::Folder(c) => assert_eq!(c.id, "c1"),
                    _ => panic!("Expected child folder"),
                }
            }
            _ => panic!("Expected parent folder"),
        }
    }

    #[test]
    fn test_add_new_folder_and_request_as_sibling() {
        let req1 = sample_request("r1", "Req 1");
        let root = Collection {
            id: "root".to_string(),
            name: "Root".to_string(),
            description: None,
            items: vec![CollectionItem::Request(req1)],
        };
        let mut app = App::new(root, Vec::new());
        app.selected_node_idx = 0;

        let folder = sample_folder("f1", "Folder 1");
        app.add_new_folder(folder);
        assert_eq!(app.root_collection.items.len(), 2);

        let req2 = sample_request("r2", "Req 2");
        app.add_new_request(req2);
        assert_eq!(app.root_collection.items.len(), 3);
    }

    #[test]
    fn test_rename_node_direct_and_nested() {
        let mut child_folder = sample_folder("c1", "Old Child");
        child_folder
            .items
            .push(CollectionItem::Request(sample_request("r_sub", "Old Sub")));

        let mut parent_folder = sample_folder("p1", "Old Parent");
        parent_folder
            .items
            .push(CollectionItem::Folder(child_folder));

        let root = Collection {
            id: "root".to_string(),
            name: "Root".to_string(),
            description: None,
            items: vec![
                CollectionItem::Request(sample_request("r_root", "Old Root Req")),
                CollectionItem::Folder(parent_folder),
            ],
        };
        let mut app = App::new(root, Vec::new());

        // Rename root request
        app.rename_node("r_root", "New Root Req");
        match &app.root_collection.items[0] {
            CollectionItem::Request(r) => assert_eq!(r.name, "New Root Req"),
            _ => panic!("Expected request"),
        }

        // Rename root folder
        app.rename_node("p1", "New Parent");
        match &app.root_collection.items[1] {
            CollectionItem::Folder(f) => assert_eq!(f.name, "New Parent"),
            _ => panic!("Expected folder"),
        }

        // Rename nested child folder
        app.rename_node("c1", "New Child");
        match &app.root_collection.items[1] {
            CollectionItem::Folder(f) => match &f.items[0] {
                CollectionItem::Folder(c) => assert_eq!(c.name, "New Child"),
                _ => panic!("Expected child folder"),
            },
            _ => panic!("Expected parent folder"),
        }

        // Rename deeply nested request
        app.rename_node("r_sub", "New Sub");
        match &app.root_collection.items[1] {
            CollectionItem::Folder(f) => match &f.items[0] {
                CollectionItem::Folder(c) => match &c.items[0] {
                    CollectionItem::Request(r) => assert_eq!(r.name, "New Sub"),
                    _ => panic!("Expected request"),
                },
                _ => panic!("Expected child folder"),
            },
            _ => panic!("Expected parent folder"),
        }

        // Rename non-existent ID
        app.rename_node("non_existent", "Whatever");
    }

    #[test]
    fn test_update_and_delete_node() {
        let mut sub_folder = sample_folder("sf1", "SubFolder");
        sub_folder
            .items
            .push(CollectionItem::Request(sample_request("r_sub", "Sub Req")));

        let root = Collection {
            id: "root".to_string(),
            name: "Root".to_string(),
            description: None,
            items: vec![
                CollectionItem::Request(sample_request("r1", "Req 1")),
                CollectionItem::Folder(sub_folder),
            ],
        };
        let mut app = App::new(root, Vec::new());

        // Update nested request
        let mut updated = sample_request("r_sub", "Updated Sub Req");
        updated.url = "https://updated.com".to_string();
        app.update_request_in_tree(&updated);

        match &app.root_collection.items[1] {
            CollectionItem::Folder(f) => match &f.items[0] {
                CollectionItem::Request(r) => {
                    assert_eq!(r.name, "Updated Sub Req");
                    assert_eq!(r.url, "https://updated.com");
                }
                _ => panic!("Expected request"),
            },
            _ => panic!("Expected folder"),
        }

        // Delete nested request
        app.delete_node("r_sub");
        match &app.root_collection.items[1] {
            CollectionItem::Folder(f) => assert_eq!(f.items.len(), 0),
            _ => panic!("Expected folder"),
        }

        // Delete root request
        app.delete_node("r1");
        assert_eq!(app.root_collection.items.len(), 1);

        // Delete non-existent
        app.delete_node("unknown");
    }

    /// `rename_recursive` as it was before commit 6797fab, word for word except
    /// that it is a free function, so its recursive call names itself rather
    /// than `Self::rename_recursive`.
    #[allow(clippy::ptr_arg)] // `&mut Vec` is part of the original being kept
    fn spec_rename_recursive(
        items: &mut Vec<CollectionItem>,
        target_id: &str,
        new_name: &str,
    ) -> bool {
        for item in items.iter_mut() {
            match item {
                CollectionItem::Request(r) if r.id == target_id => {
                    r.name = new_name.to_string();
                    return true;
                }
                CollectionItem::Folder(f) => {
                    if f.id == target_id {
                        f.name = new_name.to_string();
                        return true;
                    }
                    if spec_rename_recursive(&mut f.items, target_id, new_name) {
                        return true;
                    }
                }
                _ => {}
            }
        }
        false
    }

    /// Ids come from a pool of five, so trees hold duplicate ids (only the first
    /// match may be renamed) and targets that are missing from the tree.
    fn node_id() -> impl Strategy<Value = String> {
        (0..5u8).prop_map(|n| format!("n{n}"))
    }

    fn collection_items() -> impl Strategy<Value = Vec<CollectionItem>> {
        let request = (node_id(), "[a-z]{0,4}")
            .prop_map(|(id, name)| CollectionItem::Request(sample_request(&id, &name)));
        let tree = request.prop_recursive(4, 40, 5, |inner| {
            (node_id(), "[a-z]{0,4}", prop::collection::vec(inner, 0..5))
                .prop_map(|(id, name, items)| CollectionItem::Folder(Folder { id, name, items }))
        });
        prop::collection::vec(tree, 0..5)
    }

    proptest! {
        #[test]
        fn rename_recursive_matches_the_spec(
            items in collection_items(),
            target in node_id(),
            new_name in "[A-Z]{1,4}",
        ) {
            let mut fast = items.clone();
            let mut spec = items;

            let fast_found = App::rename_recursive(&mut fast, &target, &new_name);
            let spec_found = spec_rename_recursive(&mut spec, &target, &new_name);

            prop_assert_eq!(fast_found, spec_found);
            // The models have no PartialEq; their JSON form compares every field.
            prop_assert_eq!(
                serde_json::to_value(&fast).unwrap(),
                serde_json::to_value(&spec).unwrap()
            );
        }
    }

    /// An app holding `items` with every folder open, so every node has a row.
    fn fully_open(items: Vec<CollectionItem>) -> App<'static> {
        let root = Collection {
            id: "root".to_string(),
            name: "Root".to_string(),
            description: None,
            items,
        };
        let mut app = App::new(root, Vec::new());
        app.expanded_folders = (0..5).map(|n| format!("n{n}")).collect();
        app
    }

    proptest! {
        /// With every folder open, what is inside a node is the rows indented below it,
        /// up to the next row at its depth or above: none for a request.
        #[test]
        fn items_inside_are_the_rows_below_an_open_folder(
            items in collection_items(),
            target in node_id(),
        ) {
            let app = fully_open(items);
            let rows = app.get_visible_nodes();
            let want = match rows.iter().position(|row| row.id == target) {
                Some(at) if matches!(rows[at].node_type, NodeType::Folder { .. }) => rows[at + 1..]
                    .iter()
                    .take_while(|row| row.depth > rows[at].depth)
                    .count(),
                _ => 0,
            };
            prop_assert_eq!(app.items_inside(&target), want);
        }
    }

    #[test]
    fn items_inside_counts_every_depth() {
        let mut inner = sample_folder("n1", "inner");
        inner
            .items
            .push(CollectionItem::Request(sample_request("n2", "a")));
        let mut outer = sample_folder("n0", "outer");
        outer.items.push(CollectionItem::Folder(inner));
        outer
            .items
            .push(CollectionItem::Request(sample_request("n3", "b")));
        let app = fully_open(vec![CollectionItem::Folder(outer)]);

        assert_eq!(app.items_inside("n0"), 3);
        assert_eq!(app.items_inside("n1"), 1);
        assert_eq!(app.items_inside("n2"), 0);
        assert_eq!(app.items_inside("missing"), 0);
    }

    // The four tree walks below are the versions from before `find_mut` and
    // `find_parent_mut` replaced them, word for word except that they are free functions,
    // so their recursive calls name themselves rather than `Self::`. They are the spec the
    // shared walks must keep to, checked on random trees by the property tests after them.

    fn spec_insert_item_into_folder(
        items: &mut [CollectionItem],
        target_folder_id: &str,
        new_item: CollectionItem,
    ) -> bool {
        for item in items.iter_mut() {
            if let CollectionItem::Folder(f) = item {
                if f.id == target_folder_id {
                    f.items.push(new_item.clone());
                    return true;
                }
                // Recursively check sub-folders
                if spec_insert_item_into_folder(&mut f.items, target_folder_id, new_item.clone()) {
                    return true;
                }
            }
        }
        false
    }

    fn spec_update_recursive(items: &mut [CollectionItem], updated_req: &ApiRequest) -> bool {
        for item in items.iter_mut() {
            match item {
                CollectionItem::Request(r) if r.id == updated_req.id => {
                    *r = updated_req.clone();
                    return true;
                }
                CollectionItem::Folder(f) => {
                    if spec_update_recursive(&mut f.items, updated_req) {
                        return true;
                    }
                }
                _ => {}
            }
        }
        false
    }

    #[allow(clippy::ptr_arg)] // `&mut Vec` is part of the original being kept
    fn spec_delete_recursive(items: &mut Vec<CollectionItem>, target_id: &str) -> bool {
        // Check if the target is in the current list level
        if let Some(pos) = items.iter().position(|i| match i {
            CollectionItem::Request(r) => r.id == target_id,
            CollectionItem::Folder(f) => f.id == target_id,
        }) {
            items.remove(pos);
            return true;
        }

        // Otherwise, dig deeper into sub-folders
        for item in items.iter_mut() {
            if let CollectionItem::Folder(f) = item
                && spec_delete_recursive(&mut f.items, target_id)
            {
                return true;
            }
        }
        false
    }

    #[allow(clippy::ptr_arg)] // `&mut Vec` is part of the original being kept
    fn spec_insert_sibling_after(
        items: &mut Vec<CollectionItem>,
        target_id: &str,
        new_item: CollectionItem,
    ) -> bool {
        // Check if the target exists in the current level of the array
        if let Some(pos) = items.iter().position(|i| match i {
            CollectionItem::Request(r) => r.id == target_id,
            CollectionItem::Folder(f) => f.id == target_id,
        }) {
            // Found it! Insert the new item right below the target
            items.insert(pos + 1, new_item);
            return true;
        }

        // If not found at this level, recursively search inside sub-folders
        for item in items.iter_mut() {
            if let CollectionItem::Folder(f) = item
                && spec_insert_sibling_after(&mut f.items, target_id, new_item.clone())
            {
                return true;
            }
        }
        false
    }

    proptest! {
        #[test]
        fn update_matches_the_spec(
            items in collection_items(),
            target in node_id(),
            new_name in "[A-Z]{1,4}",
        ) {
            let updated = sample_request(&target, &new_name);
            let (mut fast, mut spec) = (items.clone(), items);
            prop_assert_eq!(
                App::update_recursive(&mut fast, &updated),
                spec_update_recursive(&mut spec, &updated)
            );
            prop_assert_eq!(json(&fast), json(&spec));
        }

        #[test]
        fn delete_matches_the_spec(items in collection_items(), target in node_id()) {
            let (mut fast, mut spec) = (items.clone(), items);
            prop_assert_eq!(
                App::delete_recursive(&mut fast, &target),
                spec_delete_recursive(&mut spec, &target)
            );
            prop_assert_eq!(json(&fast), json(&spec));
        }

        #[test]
        fn insert_into_folder_matches_the_spec(items in collection_items(), target in node_id()) {
            let new_item = CollectionItem::Request(sample_request("new", "new"));
            let (mut fast, mut spec) = (items.clone(), items);
            prop_assert_eq!(
                App::insert_item_into_folder(&mut fast, &target, new_item.clone()),
                spec_insert_item_into_folder(&mut spec, &target, new_item)
            );
            prop_assert_eq!(json(&fast), json(&spec));
        }

        #[test]
        fn insert_sibling_matches_the_spec(items in collection_items(), target in node_id()) {
            let new_item = CollectionItem::Request(sample_request("new", "new"));
            let (mut fast, mut spec) = (items.clone(), items);
            prop_assert_eq!(
                App::insert_sibling_after(&mut fast, &target, new_item.clone()),
                spec_insert_sibling_after(&mut spec, &target, new_item)
            );
            prop_assert_eq!(json(&fast), json(&spec));
        }
    }

    /// The models have no PartialEq; their JSON form compares every field.
    fn json(items: &[CollectionItem]) -> serde_json::Value {
        serde_json::to_value(items).unwrap()
    }
}
