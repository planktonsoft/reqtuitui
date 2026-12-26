//! The workspace tree as `.http` files in a directory (ADR 0001), as pure functions: [`load`]
//! builds the tree from file texts, [`render`] gives the files an edited tree needs.
//!
//! The rule, so the tree looks the same after a restart:
//! - a directory is a folder, and a `.http` file is a folder of its requests;
//! - requests directly in a folder live in that folder's own file, `<dir>/<dir name>.http`
//!   (`requests.http` at the root), whose requests show directly in the folder.
//!
//! A request is rewritten only when it changed, so an unchanged request keeps its exact
//! text, comments and handlers. Paths are relative to the workspace root and use `/`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;

use crate::http_file::{self, HttpFile, HttpRequest, RequestError};
use crate::models::{
    ApiRequest, BodyType, Collection, CollectionItem, Folder, HttpMethod, RequestBody,
};

pub const ROOT_ID: &str = "root_workspace";
/// The root folder's own file.
const ROOT_FILE: &str = "requests.http";
const EXTENSION: &str = ".http";

/// The files as last read or written, and where each tree node came from: what [`render`]
/// needs to keep unchanged requests' text.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    pub files: BTreeMap<String, HttpFile>,
    /// Directories that are folders, root excluded.
    pub dirs: BTreeSet<String>,
    folders: HashMap<String, Origin>,
    /// Request id → its file and its index in that file's [`HttpFile::requests`].
    requests: HashMap<String, (String, usize)>,
}

impl Snapshot {
    /// The snapshot, with the new folders `ids` to be written as one `.http` file each
    /// rather than as directories: an import that lays requests out in files.
    pub fn with_file_folders(mut self, ids: &[String]) -> Self {
        for id in ids {
            // No file to start from: `render` writes it fresh, then records where.
            self.folders.insert(id.clone(), Origin::File(String::new()));
        }
        self
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Origin {
    Dir(String),
    File(String),
}

/// A request in a file that could not be read; it stays in the file untouched.
#[derive(Debug, Clone, PartialEq)]
pub struct LoadError {
    pub path: String,
    /// 1-based, as a person counts requests in the file.
    pub request: usize,
    pub error: RequestError,
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} request {}: {}", self.path, self.request, self.error)
    }
}

/// A tree that can't be written as files.
#[derive(Debug, Clone, PartialEq)]
pub enum RenderError {
    /// A folder name that can't be a file or directory name.
    InvalidName(String),
    /// Two folders would be written to the same path.
    DuplicatePath(String),
    /// Folders can't go inside a `.http` file.
    FolderInFile { folder: String, file: String },
    /// A request with text a `.http` file can't hold.
    InvalidRequest { request: String, reason: String },
}

impl fmt::Display for RenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidName(name) => write!(f, "folder name {name:?} can't be a file name"),
            Self::DuplicatePath(path) => write!(f, "two folders would be saved as {path:?}"),
            Self::FolderInFile { folder, file } => {
                write!(f, "folder {folder:?} can't go inside the file {file:?}")
            }
            Self::InvalidRequest { request, reason } => {
                write!(f, "request {request:?} can't be saved: {reason}")
            }
        }
    }
}

impl std::error::Error for RenderError {}

/// The tree in `files` (path → text), named `name`. Requests that can't be read are
/// reported and left out of the tree; their text stays in the snapshot, so saving keeps it.
pub fn load(name: &str, files: BTreeMap<String, String>) -> (Collection, Snapshot, Vec<LoadError>) {
    let mut snapshot = Snapshot {
        files: files
            .iter()
            .map(|(path, text)| (path.clone(), http_file::parse(text)))
            .collect(),
        ..Snapshot::default()
    };
    snapshot.dirs = files.keys().flat_map(|p| ancestors(p)).collect();
    let mut errors = Vec::new();
    let items = dir_items("", &mut snapshot, &mut errors);
    let collection = Collection {
        id: ROOT_ID.to_string(),
        name: name.to_string(),
        description: None,
        items,
    };
    (collection, snapshot, errors)
}

/// Every directory above `path`, nearest last.
fn ancestors(path: &str) -> Vec<String> {
    let parts: Vec<&str> = path.split('/').collect();
    (1..parts.len()).map(|n| parts[..n].join("/")).collect()
}

fn dir_items(
    dir: &str,
    snapshot: &mut Snapshot,
    errors: &mut Vec<LoadError>,
) -> Vec<CollectionItem> {
    let own = own_file(dir);
    let mut items = requests_of(&own, snapshot, errors);
    let subdirs: Vec<String> = snapshot
        .dirs
        .iter()
        .filter(|d| parent(d) == dir)
        .cloned()
        .collect();
    for sub in subdirs {
        let id = format!("{sub}/");
        snapshot
            .folders
            .insert(id.clone(), Origin::Dir(sub.clone()));
        items.push(CollectionItem::Folder(Folder {
            id,
            name: base_name(&sub).to_string(),
            items: dir_items(&sub, snapshot, errors),
        }));
    }
    let files: Vec<String> = snapshot
        .files
        .keys()
        .filter(|p| parent(p) == dir && **p != own)
        .cloned()
        .collect();
    for path in files {
        snapshot
            .folders
            .insert(path.clone(), Origin::File(path.clone()));
        let name = base_name(&path).trim_end_matches(EXTENSION).to_string();
        items.push(CollectionItem::Folder(Folder {
            id: path.clone(),
            name,
            items: requests_of(&path, snapshot, errors),
        }));
    }
    items
}

fn requests_of(
    path: &str,
    snapshot: &mut Snapshot,
    errors: &mut Vec<LoadError>,
) -> Vec<CollectionItem> {
    let Some(file) = snapshot.files.get(path) else {
        return vec![];
    };
    let mut items = Vec::new();
    let in_place = file.in_place();
    let imports = file.imports();
    for (n, request) in file.requests().into_iter().enumerate() {
        match request {
            Ok(request) => {
                let id = format!("{path}#{n}");
                snapshot.requests.insert(id.clone(), (path.to_string(), n));
                let request = ApiRequest {
                    in_place: in_place.clone(),
                    imports: imports.clone(),
                    ..to_api(&request, id)
                };
                items.push(CollectionItem::Request(request));
            }
            Err(error) => errors.push(LoadError {
                path: path.to_string(),
                request: n + 1,
                error,
            }),
        }
    }
    items
}

/// The files `tree` is saved as, given the files as they were (`before`), and where each
/// node now is. Unchanged requests keep their text; changed ones are rewritten; removed
/// ones are taken out of their file.
pub fn render(tree: &Collection, before: &Snapshot) -> Result<Snapshot, RenderError> {
    let mut after = Snapshot::default();
    render_dir(&tree.items, "", Some(""), before, &mut after)?;
    Ok(after)
}

/// Writes the items of a directory folder at `dir`, which was at `origin` (`None` if new).
fn render_dir(
    items: &[CollectionItem],
    dir: &str,
    origin: Option<&str>,
    before: &Snapshot,
    after: &mut Snapshot,
) -> Result<(), RenderError> {
    let requests: Vec<&ApiRequest> = items.iter().filter_map(as_request).collect();
    let base = origin
        .map(own_file)
        .filter(|b| before.files.contains_key(b));
    // A folder's own file is written only when it holds something.
    if !requests.is_empty() || base.is_some() {
        let file = FileTarget {
            path: own_file(dir),
            from: base,
            keep_if_empty: false,
        };
        render_file(&requests, &file, before, after)?;
    }
    for folder in items.iter().filter_map(as_folder) {
        render_folder(folder, dir, before, after)?;
    }
    Ok(())
}

/// Writes a folder inside the directory `dir`: as the file it was read from, else as a
/// directory.
fn render_folder(
    folder: &Folder,
    dir: &str,
    before: &Snapshot,
    after: &mut Snapshot,
) -> Result<(), RenderError> {
    check_name(&folder.name)?;
    let origin = before.folders.get(&folder.id);
    if let Some(Origin::File(from)) = origin {
        let path = join(dir, &format!("{}{EXTENSION}", folder.name));
        let requests = file_requests(folder, &path)?;
        let file = FileTarget {
            path: path.clone(),
            from: Some(from.clone()),
            keep_if_empty: true,
        };
        render_file(&requests, &file, before, after)?;
        after.folders.insert(folder.id.clone(), Origin::File(path));
        return Ok(());
    }
    let path = join(dir, &folder.name);
    if !after.dirs.insert(path.clone()) {
        return Err(RenderError::DuplicatePath(path));
    }
    after
        .folders
        .insert(folder.id.clone(), Origin::Dir(path.clone()));
    let from = match origin {
        Some(Origin::Dir(from)) => Some(from.as_str()),
        _ => None,
    };
    render_dir(&folder.items, &path, from, before, after)
}

/// The requests in a file folder; a folder inside it is an error.
fn file_requests<'a>(folder: &'a Folder, path: &str) -> Result<Vec<&'a ApiRequest>, RenderError> {
    if let Some(inner) = folder.items.iter().find_map(as_folder) {
        return Err(RenderError::FolderInFile {
            folder: inner.name.clone(),
            file: path.to_string(),
        });
    }
    Ok(folder.items.iter().filter_map(as_request).collect())
}

/// A file to write: where, and the path of the file it was read from, if any.
struct FileTarget {
    path: String,
    from: Option<String>,
    /// A file folder stays even with no requests left: it is still a folder in the tree.
    keep_if_empty: bool,
}

/// Writes `requests` to `target.path`, starting from the file it was read from.
fn render_file(
    requests: &[&ApiRequest],
    target: &FileTarget,
    before: &Snapshot,
    after: &mut Snapshot,
) -> Result<(), RenderError> {
    let base = target.from.as_ref().and_then(|f| before.files.get(f));
    let base_requests = base.map(HttpFile::requests).unwrap_or_default();
    let (kept, new) = split_kept(requests, target.from.as_deref(), &base_requests, before);
    let mut file = base.cloned().unwrap_or_else(|| http_file::parse(""));
    for (n, request) in &kept {
        file = with_edit(file, *n, request, &base_requests)?;
    }
    let removed: Vec<usize> = (0..base_requests.len())
        .filter(|n| base_requests[*n].is_ok() && !kept.contains_key(n))
        .collect();
    for n in removed.iter().rev() {
        file = file.without_request(*n).expect("index from this file");
    }
    // The file's requests now, in order: the blocks that stayed (unreadable ones included,
    // as `None`), then the new ones. A request's index is its place in this list.
    let mut order: Vec<Option<&ApiRequest>> = (0..base_requests.len())
        .filter(|n| !removed.contains(n))
        .map(|n| kept.get(&n).copied())
        .collect();
    for request in new {
        file = file.with_new_request(&to_http(request)?);
        order.push(Some(request));
    }
    for (n, request) in order.iter().enumerate() {
        if let Some(request) = request {
            after
                .requests
                .insert(request.id.clone(), (target.path.clone(), n));
        }
    }
    store_file(file, target, after)
}

/// The requests that were in the file at `from`, by their index there, and the new ones.
fn split_kept<'a>(
    requests: &[&'a ApiRequest],
    from: Option<&str>,
    base_requests: &[Result<HttpRequest, RequestError>],
    before: &Snapshot,
) -> (BTreeMap<usize, &'a ApiRequest>, Vec<&'a ApiRequest>) {
    let mut kept = BTreeMap::new();
    let mut new = Vec::new();
    for request in requests {
        let was = before.requests.get(&request.id);
        match was {
            Some((path, n))
                if Some(path.as_str()) == from && matches!(base_requests.get(*n), Some(Ok(_))) =>
            {
                kept.insert(*n, *request);
            }
            _ => new.push(*request),
        }
    }
    (kept, new)
}

/// `file` with request `n` rewritten if `request` differs from what the file holds.
fn with_edit(
    file: HttpFile,
    n: usize,
    request: &ApiRequest,
    base_requests: &[Result<HttpRequest, RequestError>],
) -> Result<HttpFile, RenderError> {
    let now = to_http(request)?;
    let Some(Ok(old)) = base_requests.get(n) else {
        unreachable!("split_kept keeps only readable requests")
    };
    // Compared as written, so a difference the file can't show (header order, say) doesn't
    // rewrite the block and lose its comments.
    if to_http(&to_api(old, request.id.clone()))? == now {
        return Ok(file);
    }
    Ok(file.with_request(n, &now).expect("index from this file"))
}

fn store_file(
    file: HttpFile,
    target: &FileTarget,
    after: &mut Snapshot,
) -> Result<(), RenderError> {
    if !target.keep_if_empty && http_file::print(&file).is_empty() {
        return Ok(());
    }
    if after.files.insert(target.path.clone(), file).is_some() {
        return Err(RenderError::DuplicatePath(target.path.clone()));
    }
    Ok(())
}

fn as_request(item: &CollectionItem) -> Option<&ApiRequest> {
    match item {
        CollectionItem::Request(r) => Some(r),
        CollectionItem::Folder(_) => None,
    }
}

fn as_folder(item: &CollectionItem) -> Option<&Folder> {
    match item {
        CollectionItem::Folder(f) => Some(f),
        CollectionItem::Request(_) => None,
    }
}

/// A folder name must be a plain file name that isn't hidden, so a scan finds it again.
fn check_name(name: &str) -> Result<(), RenderError> {
    let bad =
        name.is_empty() || name.starts_with('.') || name.contains(['/', '\\', '\n', '\r', '\0']);
    if bad {
        return Err(RenderError::InvalidName(name.to_string()));
    }
    Ok(())
}

/// The file whose requests show directly in the folder at `dir`.
fn own_file(dir: &str) -> String {
    match dir {
        "" => ROOT_FILE.to_string(),
        dir => join(dir, &format!("{}{EXTENSION}", base_name(dir))),
    }
}

fn join(dir: &str, name: &str) -> String {
    match dir {
        "" => name.to_string(),
        dir => format!("{dir}/{name}"),
    }
}

fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

fn base_name(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

/// A request read from a file, as the app edits it. Without a name it is called by its URL;
/// the body type follows the `Content-Type` header; a repeated header is merged, not
/// dropped.
pub fn to_api(request: &HttpRequest, id: String) -> ApiRequest {
    let content_type = request
        .headers
        .iter()
        .rev()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
        .map(|(_, value)| value.to_ascii_lowercase());
    let body_type = match (&request.body, content_type) {
        // Its body is where more `run` lines go, so there is room for one.
        _ if request.method == HttpMethod::RUN => BodyType::RawText,
        (None, _) => BodyType::None,
        (Some(_), Some(ct)) if ct.contains("json") => BodyType::RawJson,
        (Some(_), Some(ct)) if ct.contains("x-www-form-urlencoded") => BodyType::FormData,
        (Some(_), _) => BodyType::RawText,
    };
    ApiRequest {
        in_place: Default::default(),
        imports: vec![],
        id,
        name: match request.name.as_str() {
            "" => request.url.clone(),
            name => name.to_string(),
        },
        url: request.url.clone(),
        method: request.method.clone(),
        headers: crate::headers::merge(request.headers.iter().cloned()),
        response_handlers: request.response_handlers.clone(),
        pre_request: request.pre_request.clone(),
        save_to: request.save_to.clone().map(Box::new),
        directives: Box::new(request.directives.clone()),
        body: RequestBody {
            body_type,
            content: request.body.clone(),
        },
    }
}

/// Whether `request` can be written to a `.http` file; else why not.
pub fn check_writable(request: &ApiRequest) -> Result<(), String> {
    to_http(request).map(drop).map_err(|e| match e {
        RenderError::InvalidRequest { reason, .. } => reason,
        other => other.to_string(),
    })
}

/// A request as written to a file: headers sorted by name, and a body only for a body
/// type with text, with the `Content-Type` the engine would send if none is set.
fn to_http(request: &ApiRequest) -> Result<HttpRequest, RenderError> {
    let invalid = |reason: String| RenderError::InvalidRequest {
        request: request.name.clone(),
        reason,
    };
    one_line("name", &request.name).map_err(invalid)?;
    one_line("URL", &request.url).map_err(invalid)?;
    if request.method == HttpMethod::RUN {
        runs_only(request).map_err(invalid)?;
    }
    let mut headers = written_headers(request).map_err(invalid)?;
    let body = written_body(request).map_err(invalid)?;
    let has_type = headers
        .iter()
        .any(|(n, _)| n.eq_ignore_ascii_case("content-type"));
    let default_type = written_content_type(request);
    if let (true, false, Some(ct)) = (body.is_some(), has_type, default_type) {
        headers.push(("Content-Type".to_string(), ct.to_string()));
        headers.sort();
    }
    Ok(HttpRequest {
        response_handlers: vec![],
        pre_request: vec![],
        name: request.name.clone(),
        method: request.method.clone(),
        url: request.url.trim().to_string(),
        headers,
        body,
        save_to: None,
        directives: Default::default(),
    })
}

/// The `Content-Type` a saved request gets when it sets none: its body type's, except for
/// a GraphQL request, which the engine always sends as JSON, so the file needs none.
fn written_content_type(request: &ApiRequest) -> Option<&'static str> {
    match request.method {
        // A WebSocket request's messages carry no type the file must name.
        HttpMethod::GRAPHQL | HttpMethod::WEBSOCKET | HttpMethod::RUN => None,
        _ => crate::engine::default_content_type(&request.body.body_type),
    }
}

/// Whether `block`, a `run` block, holds only lines its file would read back: `run` lines.
fn runs_only(block: &ApiRequest) -> Result<(), String> {
    if !block.headers.is_empty() {
        return Err("a run block has no headers: set them in the file it runs".into());
    }
    if block.url.trim().is_empty() {
        return Err("it runs nothing: write #name or ./file.http".into());
    }
    crate::reuse::run_lines(block).map(drop)
}

fn one_line(what: &str, text: &str) -> Result<(), String> {
    match text.contains(['\n', '\r']) {
        true => Err(format!("its {what} has a line break")),
        false => Ok(()),
    }
}

/// The headers, trimmed and sorted by name; one a file would read differently is an error.
fn written_headers(request: &ApiRequest) -> Result<Vec<(String, String)>, String> {
    let mut headers: Vec<(String, String)> = request
        .headers
        .iter()
        .map(|(name, value)| (name.trim().to_string(), value.trim().to_string()))
        .collect();
    headers.sort();
    for (name, value) in &headers {
        one_line("header", &format!("{name}{value}"))?;
        let reads_as_other = name.is_empty()
            || name.contains(':')
            || name.starts_with('#')
            || name.starts_with("//");
        if reads_as_other {
            return Err(format!("header name {name:?} can't be written"));
        }
    }
    Ok(headers)
}

/// The body to write: only for a body type with text, without trailing blank lines.
fn written_body(request: &ApiRequest) -> Result<Option<String>, String> {
    let text = match (&request.body.body_type, &request.body.content) {
        (BodyType::None, _) | (_, None) => return Ok(None),
        (_, Some(text)) => text.trim_end(),
    };
    if text.trim().is_empty() {
        return Ok(None);
    }
    if text
        .lines()
        .any(|l| l.starts_with("###") || l.starts_with('>'))
    {
        return Err("a body line starts with `###` or `>`, which would end the request".into());
    }
    Ok(Some(text.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn files(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(p, t)| (p.to_string(), t.to_string()))
            .collect()
    }

    fn texts(snapshot: &Snapshot) -> BTreeMap<String, String> {
        snapshot
            .files
            .iter()
            .map(|(p, f)| (p.clone(), http_file::print(f)))
            .collect()
    }

    /// The tree as names, for comparing shapes: `d/` a folder, `r` a request.
    fn shape(items: &[CollectionItem]) -> Vec<String> {
        let mut out = Vec::new();
        for item in items {
            match item {
                CollectionItem::Request(r) => out.push(r.name.clone()),
                CollectionItem::Folder(f) => {
                    out.push(format!("{}/", f.name));
                    out.extend(shape(&f.items).into_iter().map(|s| format!("  {s}")));
                }
            }
        }
        out
    }

    fn request(name: &str, url: &str) -> ApiRequest {
        ApiRequest {
            in_place: Default::default(),
            imports: vec![],
            id: uuid::Uuid::new_v4().to_string(),
            name: name.to_string(),
            url: url.to_string(),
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

    fn folder_mut<'a>(items: &'a mut [CollectionItem], name: &str) -> &'a mut Folder {
        items
            .iter_mut()
            .find_map(|i| match i {
                CollectionItem::Folder(f) if f.name == name => Some(f),
                _ => None,
            })
            .expect("folder")
    }

    const SAMPLE: [(&str, &str); 4] = [
        ("requests.http", "### Health\nGET /health\n"),
        ("users/users.http", "### List users\nGET /users\n"),
        (
            "users/admin.http",
            "@host = x\n\n### Ban\n// careful\nPOST {{host}}/ban\nContent-Type: application/json\n\n{\"id\": 1}\n\n> {% client.test(\"ok\") %}\n### Unban\nPOST /unban\n",
        ),
        ("billing/invoices.http", "GET /invoices\n"),
    ];

    #[test]
    fn directories_and_files_are_folders_and_own_files_are_not() {
        let (tree, _, errors) = load("ws", files(&SAMPLE));
        assert!(errors.is_empty());
        assert_eq!(
            shape(&tree.items),
            [
                "Health",
                "billing/",
                "  invoices/",
                "    /invoices",
                "users/",
                "  List users",
                "  admin/",
                "    Ban",
                "    Unban",
            ]
        );
    }

    #[test]
    fn every_request_read_from_a_file_has_the_files_in_place_variables() {
        fn all(items: &[CollectionItem]) -> Vec<&ApiRequest> {
            items
                .iter()
                .flat_map(|item| match item {
                    CollectionItem::Request(r) => vec![r],
                    CollectionItem::Folder(f) => all(&f.items),
                })
                .collect()
        }
        let (tree, _, _) = load("ws", files(&SAMPLE));
        let host = vec![("host".to_string(), "x".to_string())];
        for request in all(&tree.items) {
            let want = if ["Ban", "Unban"].contains(&request.name.as_str()) {
                host.clone()
            } else {
                vec![]
            };
            assert_eq!(request.in_place, want, "{}", request.name);
        }
    }

    #[test]
    fn a_request_read_from_a_file_has_its_method_headers_and_body() {
        let (tree, _, _) = load("ws", files(&SAMPLE));
        let users = folder_mut(&mut tree.items.clone(), "users").clone();
        let CollectionItem::Folder(admin) = &users.items[1] else {
            panic!()
        };
        let CollectionItem::Request(ban) = &admin.items[0] else {
            panic!()
        };
        assert_eq!(ban.method, HttpMethod::POST);
        assert_eq!(ban.url, "{{host}}/ban");
        assert_eq!(ban.headers["Content-Type"], "application/json");
        assert_eq!(ban.body.body_type, BodyType::RawJson);
        assert_eq!(ban.body.content.as_deref(), Some("{\"id\": 1}"));
    }

    #[test]
    fn a_request_that_cannot_be_read_is_reported_and_kept_in_its_file() {
        let src = "### A\nTRACE /a\n### B\nGET /b\n";
        let (tree, snapshot, errors) = load("ws", files(&[("x.http", src)]));
        assert_eq!(
            errors.iter().map(ToString::to_string).collect::<Vec<_>>(),
            ["x.http request 1: method \"TRACE\" is not supported"]
        );
        assert_eq!(shape(&tree.items), ["x/", "  B"]);
        assert_eq!(texts(&render(&tree, &snapshot).unwrap())["x.http"], src);
    }

    #[test]
    fn saving_an_unchanged_tree_writes_the_same_bytes() {
        let (tree, snapshot, _) = load("ws", files(&SAMPLE));
        let after = render(&tree, &snapshot).unwrap();
        assert_eq!(texts(&after), files(&SAMPLE));
        assert_eq!(after.dirs, snapshot.dirs);
    }

    #[test]
    fn editing_a_request_rewrites_only_its_block() {
        let (mut tree, snapshot, _) = load("ws", files(&SAMPLE));
        let users = folder_mut(&mut tree.items, "users");
        let admin = folder_mut(&mut users.items, "admin");
        let CollectionItem::Request(unban) = &mut admin.items[1] else {
            panic!()
        };
        unban.url = "/unban/2".into();

        let after = texts(&render(&tree, &snapshot).unwrap());

        assert_eq!(
            after["users/admin.http"],
            "@host = x\n\n### Ban\n// careful\nPOST {{host}}/ban\nContent-Type: application/json\n\n{\"id\": 1}\n\n> {% client.test(\"ok\") %}\n### Unban\nPOST /unban/2\n\n"
        );
        assert_eq!(after["requests.http"], SAMPLE[0].1);
    }

    #[test]
    fn new_requests_go_to_their_folders_own_file_or_the_file_they_are_in() {
        let (mut tree, snapshot, _) = load("ws", files(&SAMPLE));
        tree.items
            .push(CollectionItem::Request(request("Root", "/r")));
        let billing = folder_mut(&mut tree.items, "billing");
        billing
            .items
            .push(CollectionItem::Request(request("Own", "/o")));
        folder_mut(&mut billing.items, "invoices")
            .items
            .push(CollectionItem::Request(request("Pay", "/p")));

        let after = render(&tree, &snapshot).unwrap();
        let text = texts(&after);

        assert_eq!(
            text["requests.http"],
            "### Health\nGET /health\n### Root\nGET /r\n\n"
        );
        assert_eq!(text["billing/billing.http"], "### Own\nGET /o\n\n");
        assert_eq!(
            text["billing/invoices.http"],
            "GET /invoices\n### Pay\nGET /p\n\n"
        );
        let (reloaded, _, _) = load("ws", text);
        assert_eq!(
            shape(&reloaded.items),
            sorted_shape(&tree.items),
            "same tree after a restart, a folder's own requests first"
        );
    }

    #[test]
    fn removed_requests_and_folders_leave_their_files() {
        let (mut tree, snapshot, _) = load("ws", files(&SAMPLE));
        let users = folder_mut(&mut tree.items, "users");
        folder_mut(&mut users.items, "admin").items.remove(0);
        users.items.remove(0); // "List users", the only request in users.http
        tree.items
            .retain(|i| !matches!(i, CollectionItem::Folder(f) if f.name == "billing"));

        let after = render(&tree, &snapshot).unwrap();
        let text = texts(&after);

        assert_eq!(
            text["users/admin.http"],
            "@host = x\n\n### Unban\nPOST /unban\n"
        );
        assert!(
            !text.contains_key("users/users.http"),
            "an emptied own file goes"
        );
        assert!(!text.contains_key("billing/invoices.http"));
        assert!(!after.dirs.contains("billing"));
    }

    #[test]
    fn renamed_folders_move_their_files_and_keep_their_text() {
        let (mut tree, snapshot, _) = load("ws", files(&SAMPLE));
        let users = folder_mut(&mut tree.items, "users");
        users.name = "people".into();
        folder_mut(&mut users.items, "admin").name = "staff".into();

        let text = texts(&render(&tree, &snapshot).unwrap());

        assert_eq!(text["people/people.http"], SAMPLE[1].1);
        assert_eq!(text["people/staff.http"], SAMPLE[2].1);
        assert!(!text.contains_key("users/users.http"));
    }

    /// Every request in `tree` points, in `snapshot`, at a block in its file that reads
    /// back as the same request: what the next save relies on to find its block.
    fn assert_points_at_own_blocks(items: &[CollectionItem], snapshot: &Snapshot) {
        for item in items {
            match item {
                CollectionItem::Request(r) => {
                    let (path, n) = &snapshot.requests[&r.id];
                    let in_file = snapshot.files[path].requests().remove(*n).unwrap();
                    assert_eq!(
                        to_http(&to_api(&in_file, r.id.clone())).unwrap(),
                        to_http(r).unwrap(),
                        "{} -> {path} #{n}",
                        r.name
                    );
                }
                CollectionItem::Folder(f) => assert_points_at_own_blocks(&f.items, snapshot),
            }
        }
    }

    #[test]
    fn after_a_save_every_request_points_at_its_block() {
        let src = "### A\nGET /a\n### Bad\nTRACE /x\n### B\nGET /b\n### C\nGET /c\n";
        let (mut tree, snapshot, _) = load("ws", files(&[("f.http", src)]));
        let f = folder_mut(&mut tree.items, "f");
        f.items.remove(0); // A, before the unreadable block
        f.items.push(CollectionItem::Request(request("D", "/d")));

        let after = render(&tree, &snapshot).unwrap();
        assert_eq!(
            texts(&after)["f.http"],
            "### Bad\nTRACE /x\n### B\nGET /b\n### C\nGET /c\n### D\nGET /d\n\n"
        );
        assert_points_at_own_blocks(&tree.items, &after);

        // The next save finds each block again: editing C changes C only.
        let f = folder_mut(&mut tree.items, "f");
        let CollectionItem::Request(c) = &mut f.items[1] else {
            panic!()
        };
        c.url = "/c2".into();
        let again = render(&tree, &after).unwrap();
        assert_eq!(
            texts(&again)["f.http"],
            "### Bad\nTRACE /x\n### B\nGET /b\n### C\nGET /c2\n\n### D\nGET /d\n\n"
        );
    }

    #[test]
    fn a_request_moved_to_another_file_leaves_the_old_one() {
        let (mut tree, snapshot, _) = load("ws", files(&SAMPLE));
        let health = tree.items.remove(0);
        let billing = folder_mut(&mut tree.items, "billing");
        folder_mut(&mut billing.items, "invoices")
            .items
            .insert(0, health);

        let after = render(&tree, &snapshot).unwrap();
        let text = texts(&after);

        assert!(!text.contains_key("requests.http"));
        assert_eq!(
            text["billing/invoices.http"],
            "GET /invoices\n### Health\nGET /health\n\n"
        );
        assert_points_at_own_blocks(&tree.items, &after);
    }

    #[test]
    fn folder_names_a_scan_would_not_find_again_are_refused() {
        for name in ["", ".hidden", "a/b", "a\\b", "two\nlines"] {
            assert_eq!(
                check_name(name),
                Err(RenderError::InvalidName(name.into())),
                "{name:?}"
            );
        }
        assert_eq!(check_name("ok name"), Ok(()));
    }

    #[test]
    fn header_names_a_file_would_read_as_something_else_are_refused() {
        for name in ["Bad:Name", "#comment", "//comment"] {
            let mut r = request("R", "/r");
            r.headers.insert(name.into(), "v".into());
            assert!(
                matches!(to_http(&r), Err(RenderError::InvalidRequest { .. })),
                "{name:?}"
            );
        }
        let mut r = request("R", "/r");
        r.headers.insert("  ".into(), "v".into());
        assert!(to_http(&r).is_err(), "a blank name");
        r.headers.clear();
        r.headers.insert("X-Ok".into(), "a: b # c".into());
        assert!(to_http(&r).is_ok());
    }

    #[test]
    fn the_body_type_follows_the_content_type() {
        let src = "\
### Json
POST /j
Content-Type: application/vnd.api+json

{}

### Form
POST /f
content-type: application/x-www-form-urlencoded

a=1

### Text
POST /t
Content-Type: text/plain

hi

### Untyped
POST /u

hi

### Empty
POST /e
Content-Type: application/json
";
        let (tree, _, _) = load("ws", files(&[("t.http", src)]));
        let CollectionItem::Folder(t) = &tree.items[0] else {
            panic!()
        };
        let types: Vec<BodyType> = t
            .items
            .iter()
            .filter_map(as_request)
            .map(|r| r.body.body_type.clone())
            .collect();
        assert_eq!(
            types,
            [
                BodyType::RawJson,
                BodyType::FormData,
                BodyType::RawText,
                BodyType::RawText,
                BodyType::None,
            ]
        );
    }

    #[test]
    fn a_graphql_request_is_read_and_written_back_with_its_query_and_variables() {
        let src = "### users\nGRAPHQL /graphql\n\nquery { users { id } }\n\n{\"n\": 3}\n";
        let (mut tree, snapshot, _) = load("ws", files(&[("g.http", src)]));
        let CollectionItem::Folder(g) = &mut tree.items[0] else {
            panic!()
        };
        let CollectionItem::Request(users) = &mut g.items[0] else {
            panic!()
        };
        assert_eq!(users.method, HttpMethod::GRAPHQL);
        assert_eq!(users.body.body_type, BodyType::RawText);
        users.url = "/gql".into();
        let after = texts(&render(&tree, &snapshot).unwrap());
        assert_eq!(
            after["g.http"],
            "### users\nGRAPHQL /gql\n\nquery { users { id } }\n\n{\"n\": 3}\n\n"
        );
    }

    #[test]
    fn a_tree_files_cannot_hold_is_an_error() {
        let (tree, snapshot, _) = load("ws", files(&SAMPLE));
        type Edit = fn(&mut Collection);
        let cases: [(Edit, RenderError); 5] = [
            (
                |t| folder_mut(&mut t.items, "users").name = "a/b".into(),
                RenderError::InvalidName("a/b".into()),
            ),
            (
                |t| folder_mut(&mut t.items, "users").name = "billing".into(),
                RenderError::DuplicatePath("billing".into()),
            ),
            (
                |t| {
                    let users = folder_mut(&mut t.items, "users");
                    folder_mut(&mut users.items, "admin").name = "users".into();
                },
                RenderError::DuplicatePath("users/users.http".into()),
            ),
            (
                |t| {
                    let users = folder_mut(&mut t.items, "users");
                    folder_mut(&mut users.items, "admin")
                        .items
                        .push(CollectionItem::Folder(Folder {
                            id: "new".into(),
                            name: "Inner".into(),
                            items: vec![],
                        }));
                },
                RenderError::FolderInFile {
                    folder: "Inner".into(),
                    file: "users/admin.http".into(),
                },
            ),
            (
                |t| {
                    t.items
                        .push(CollectionItem::Request(request("Two\nlines", "/x")))
                },
                RenderError::InvalidRequest {
                    request: "Two\nlines".into(),
                    reason: "its name has a line break".into(),
                },
            ),
        ];
        for (edit, expected) in cases {
            let mut tree = tree.clone();
            edit(&mut tree);
            assert_eq!(render(&tree, &snapshot), Err(expected));
        }
    }

    #[test]
    fn render_errors_say_what_and_where() {
        let shown = [
            RenderError::InvalidName(".x".into()),
            RenderError::DuplicatePath("a".into()),
            RenderError::FolderInFile {
                folder: "f".into(),
                file: "a.http".into(),
            },
            RenderError::InvalidRequest {
                request: "r".into(),
                reason: "why".into(),
            },
        ]
        .map(|e| e.to_string());
        assert_eq!(
            shown,
            [
                "folder name \".x\" can't be a file name",
                "two folders would be saved as \"a\"",
                "folder \"f\" can't go inside the file \"a.http\"",
                "request \"r\" can't be saved: why",
            ]
        );
    }

    #[test]
    fn a_new_folder_is_a_directory_saved_once_it_holds_a_request() {
        let mut tree = load("ws", BTreeMap::new()).0;
        tree.items.push(CollectionItem::Folder(Folder {
            id: "f1".into(),
            name: "New".into(),
            items: vec![],
        }));
        let after = render(&tree, &Snapshot::default()).unwrap();
        assert!(after.files.is_empty());
        assert_eq!(after.dirs, BTreeSet::from(["New".to_string()]));

        let CollectionItem::Folder(new) = &mut tree.items[0] else {
            panic!()
        };
        new.items.push(CollectionItem::Request(request("R", "/r")));
        let after = render(&tree, &after).unwrap();
        assert_eq!(texts(&after)["New/New.http"], "### R\nGET /r\n\n");
    }

    #[test]
    fn a_new_folder_marked_as_a_file_is_written_as_one_and_reads_back_as_one() {
        let mut tree = load("ws", BTreeMap::new()).0;
        let mut api = Folder {
            id: "api".into(),
            name: "Api".into(),
            items: vec![CollectionItem::Request(request("Health", "/health"))],
        };
        api.items.push(CollectionItem::Folder(Folder {
            id: "pets".into(),
            name: "pets".into(),
            items: vec![CollectionItem::Request(request("List", "/pets"))],
        }));
        tree.items.push(CollectionItem::Folder(api));
        let before = Snapshot::default().with_file_folders(&["pets".to_string()]);
        let after = render(&tree, &before).unwrap();
        assert_eq!(
            texts(&after),
            files(&[
                ("Api/Api.http", "### Health\nGET /health\n\n"),
                ("Api/pets.http", "### List\nGET /pets\n\n"),
            ])
        );
        let (read, _, errors) = load("ws", texts(&after));
        assert!(errors.is_empty());
        assert_eq!(
            shape(&read.items),
            ["Api/", "  Health", "  pets/", "    List"]
        );
    }

    #[test]
    fn written_requests_read_back_as_they_were_sent() {
        let mut sent = request("Create", "/c");
        sent.method = HttpMethod::POST;
        sent.body = RequestBody {
            body_type: BodyType::RawJson,
            content: Some("{\"a\": 1}\n\n".into()),
        };
        sent.headers.insert(" X-Trace ".into(), " on ".into());
        let mut tree = load("ws", BTreeMap::new()).0;
        tree.items.push(CollectionItem::Request(sent));

        let text = texts(&render(&tree, &Snapshot::default()).unwrap());

        assert_eq!(
            text["requests.http"],
            "### Create\nPOST /c\nContent-Type: application/json\nX-Trace: on\n\n{\"a\": 1}\n\n"
        );
    }

    #[test]
    fn a_body_line_that_would_end_the_request_is_refused() {
        let mut bad = request("B", "/b");
        bad.body = RequestBody {
            body_type: BodyType::RawText,
            content: Some("ok\n> not a handler".into()),
        };
        let mut tree = load("ws", BTreeMap::new()).0;
        tree.items.push(CollectionItem::Request(bad));
        assert!(matches!(
            render(&tree, &Snapshot::default()),
            Err(RenderError::InvalidRequest { .. })
        ));
    }

    /// A tree of directory folders and requests with names files can hold.
    fn tree_items(depth: u32) -> BoxedStrategy<Vec<CollectionItem>> {
        let request = ("[A-Za-z][A-Za-z0-9 ]{0,6}", "/[a-z0-9]{0,6}")
            .prop_map(|(n, u)| CollectionItem::Request(request(n.trim(), &u)));
        let leaf = prop::collection::vec(request.clone(), 0..3);
        if depth == 0 {
            return leaf.boxed();
        }
        let folder = ("[a-z]{1,4}", tree_items(depth - 1)).prop_map(|(name, items)| {
            CollectionItem::Folder(Folder {
                id: uuid::Uuid::new_v4().to_string(),
                name,
                items,
            })
        });
        prop::collection::vec(prop_oneof![request, folder], 0..4).boxed()
    }

    proptest! {
        /// A saved tree reads back as the same tree, and saving that unchanged tree writes
        /// the same bytes.
        #[test]
        fn a_saved_tree_reads_back_the_same_and_saves_unchanged(items in tree_items(2)) {
            let tree = Collection { id: ROOT_ID.into(), name: "ws".into(), description: None, items };
            let Ok(saved) = render(&tree, &Snapshot::default()) else {
                return Ok(()); // two folders with one name: refused, tested above
            };
            assert_points_at_own_blocks(&tree.items, &saved);
            let text = texts(&saved);
            let (reloaded, snapshot, errors) = load("ws", text.clone());
            prop_assert!(errors.is_empty());
            // Requests directly in a folder come first after a reload.
            prop_assert_eq!(sorted_shape(&reloaded.items), sorted_shape(&tree.items));
            prop_assert_eq!(texts(&render(&reloaded, &snapshot).unwrap()), text);
        }
    }

    /// Like [`shape`], with each folder's requests first, then folders by name.
    fn sorted_shape(items: &[CollectionItem]) -> Vec<String> {
        // Request order within a file is kept; folders come back sorted by name.
        let requests: Vec<&ApiRequest> = items.iter().filter_map(as_request).collect();
        let mut folders: Vec<&Folder> = items
            .iter()
            .filter_map(as_folder)
            .filter(|f| has_requests(f))
            .collect();
        folders.sort_by(|a, b| a.name.cmp(&b.name));
        let mut out: Vec<String> = requests.iter().map(|r| r.name.clone()).collect();
        for f in folders {
            out.push(format!("{}/", f.name));
            out.extend(sorted_shape(&f.items).into_iter().map(|s| format!("  {s}")));
        }
        out
    }

    /// Whether a folder will still be there after a restart: only directories holding a
    /// `.http` file are found again.
    fn has_requests(folder: &Folder) -> bool {
        folder.items.iter().any(|i| match i {
            CollectionItem::Request(_) => true,
            CollectionItem::Folder(f) => has_requests(f),
        })
    }

    #[test]
    fn a_run_block_holds_run_lines_and_nothing_else() {
        let block = |url: &str, body: &str| {
            let mut block = request("go", url);
            block.method = HttpMethod::RUN;
            block.headers.clear();
            block.body.body_type = BodyType::RawText;
            block.body.content = Some(body.into());
            block
        };
        let refused = |block: &ApiRequest| to_http(block).unwrap_err().to_string();
        assert_eq!(to_http(&block("#x", "")).unwrap().body, None);
        assert_eq!(
            to_http(&block("#x", "run #y")).unwrap().body.as_deref(),
            Some("run #y")
        );
        assert!(refused(&block("#x", "GET /")).contains("\"GET /\" is not a 'run' line"));
        assert!(refused(&block(" ", "")).contains("it runs nothing"));
        let mut with_header = block("#x", "");
        with_header.headers.insert("A".into(), "b".into());
        assert!(refused(&with_header).contains("no headers"));
    }

    #[test]
    fn a_loaded_file_gives_its_requests_the_files_it_imports() {
        let files = BTreeMap::from([(
            "a.http".to_string(),
            "import ./b.http\n\nrun #x\n\n### y\nGET /\n".to_string(),
        )]);
        let (collection, _, errors) = load("w", files);
        assert!(errors.is_empty());
        let entries = crate::variables::requests_at(&collection, "a.http").unwrap();
        let requests: Vec<ApiRequest> = entries.into_iter().map(|(_, r)| r.unwrap()).collect();
        assert!(requests.iter().all(|r| r.imports == ["./b.http"]));
        assert_eq!(requests[0].name, "run #x");
        assert_eq!(requests[0].body.body_type, BodyType::RawText);
        assert!(crate::variables::requests_at(&collection, "b.http").is_err());
        assert_eq!(
            crate::variables::in_reach(&collection, &requests[0]).len(),
            2
        );
    }
}
