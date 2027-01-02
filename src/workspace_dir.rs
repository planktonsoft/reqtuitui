//! The workspace directory on disk: [`scan`] reads its `.http` files, [`Workspace::save`]
//! writes the files an edited tree needs. The decisions are in `workspace.rs`; this module
//! only reads and writes.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::env_file::{self, EnvFiles, PRIVATE_FILE, SHARED_FILE};
use crate::http_file;
use crate::models::{Collection, Environment};
use crate::workspace::{self, RenderError, Snapshot};

/// A read or write in the workspace directory that failed.
#[derive(Debug)]
pub struct WorkspaceIoError {
    /// What was being done, e.g. "write".
    operation: &'static str,
    path: PathBuf,
    source: io::Error,
}

impl fmt::Display for WorkspaceIoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {:?}: {}", self.operation, self.path, self.source)
    }
}

impl Error for WorkspaceIoError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.source)
    }
}

fn context(operation: &'static str, path: &Path) -> impl FnOnce(io::Error) -> WorkspaceIoError {
    let path = path.to_path_buf();
    move |source| WorkspaceIoError {
        operation,
        path,
        source,
    }
}

/// The file [`scan`] names `name` (relative, `/`-separated) under `root`, with the
/// platform's own separator throughout, so a path shown on Windows doesn't mix `\` and `/`.
pub fn file_path(root: &Path, name: &str) -> PathBuf {
    name.split('/')
        .fold(root.to_path_buf(), |path, part| path.join(part))
}

/// Every `.http` file under `root`, path (relative, `/`-separated) → text. Hidden
/// directories are not entered. A missing `root` is an empty workspace: the first save
/// creates it.
pub fn scan(root: &Path) -> Result<BTreeMap<String, String>, WorkspaceIoError> {
    let mut files = BTreeMap::new();
    if root.exists() {
        scan_dir(root, "", &mut files)?;
    }
    Ok(files)
}

fn scan_dir(
    root: &Path,
    dir: &str,
    files: &mut BTreeMap<String, String>,
) -> Result<(), WorkspaceIoError> {
    for entry in dir_entries(root, dir)? {
        if entry.is_dir {
            if is_scanned(&entry.name) {
                scan_dir(root, &entry.path, files)?;
            }
            continue;
        }
        if entry.name.ends_with(".http") {
            let text = fs::read_to_string(&entry.full).map_err(context("read", &entry.full))?;
            files.insert(entry.path, text);
        }
    }
    Ok(())
}

/// Whether a scan enters the directory `name`: not hidden ones, which hold tool state.
fn is_scanned(name: &str) -> bool {
    !name.starts_with('.')
}

/// One thing in a directory.
struct Entry {
    name: String,
    /// Relative to the root, `/`-separated.
    path: String,
    full: PathBuf,
    is_dir: bool,
}

/// What is in `dir`, except names that aren't UTF-8: those can't be a folder or request
/// name, so they aren't the app's.
fn dir_entries(root: &Path, dir: &str) -> Result<Vec<Entry>, WorkspaceIoError> {
    // `join("")` would add a trailing `/` to the root's name in errors.
    let full = match dir {
        "" => root.to_path_buf(),
        dir => root.join(dir),
    };
    let entries = fs::read_dir(&full).map_err(context("read directory", &full))?;
    entries
        .map(|entry| {
            let entry = entry.map_err(context("read directory", &full))?;
            let kind = entry
                .file_type()
                .map_err(context("read file type", &entry.path()))?;
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                return Ok(None);
            };
            let path = match dir {
                "" => name.clone(),
                dir => format!("{dir}/{name}"),
            };
            Ok(Some(Entry {
                name,
                path,
                full: entry.path(),
                is_dir: kind.is_dir(),
            }))
        })
        .filter_map(Result::transpose)
        .collect()
}

/// The workspace directory and what was last read from or written to it.
pub struct Workspace {
    root: PathBuf,
    /// Interior mutability: the shell performs effects through `&self`, and only a save
    /// changes these.
    snapshot: RefCell<Snapshot>,
    envs: RefCell<EnvFiles>,
}

impl Workspace {
    pub fn new(root: PathBuf, snapshot: Snapshot, envs: EnvFiles) -> Self {
        Self {
            root,
            snapshot: RefCell::new(snapshot),
            envs: RefCell::new(envs),
        }
    }

    /// Writes the env files `envs` need. Only a file whose content changed is written. The
    /// private file is created readable by its owner only, and listed in the workspace's
    /// `.gitignore` first, so a secret is never in a file git would pick up.
    pub fn save_environments(&self, envs: &[Environment]) -> Result<(), WorkspaceIoError> {
        let before = self.envs.borrow().clone();
        let after = before.with_environments(envs);
        if before.shared != after.shared {
            self.write_env_file(SHARED_FILE, &after.shared, |path, text| {
                fs::write(path, text)
            })?;
        }
        if before.private != after.private {
            ignore_in_git(&self.root, PRIVATE_FILE)?;
            self.write_env_file(PRIVATE_FILE, &after.private, write_owner_only)?;
        }
        *self.envs.borrow_mut() = after;
        Ok(())
    }

    fn write_env_file(
        &self,
        name: &str,
        file: &serde_json::Map<String, serde_json::Value>,
        write: fn(&Path, String) -> io::Result<()>,
    ) -> Result<(), WorkspaceIoError> {
        fs::create_dir_all(&self.root).map_err(context("create directory", &self.root))?;
        let path = self.root.join(name);
        write(&path, env_file::print(file)).map_err(context("write", &path))
    }

    /// Whether no `.http` file was read or written yet.
    pub fn is_empty(&self) -> bool {
        self.snapshot.borrow().files.is_empty()
    }

    /// Writes the files `tree` needs and removes those it no longer has. Only files whose
    /// text changed are written; directories left empty by a removed folder are removed.
    pub fn save(&self, tree: &Collection) -> Result<(), SaveError> {
        let before = self.snapshot.borrow();
        let after = workspace::render(tree, &before).map_err(SaveError::Render)?;
        write(&self.root, &before, &after).map_err(SaveError::Io)?;
        drop(before);
        *self.snapshot.borrow_mut() = after;
        Ok(())
    }
}

/// Why a save did not happen.
#[derive(Debug)]
pub enum SaveError {
    Render(RenderError),
    Io(WorkspaceIoError),
}

impl fmt::Display for SaveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Render(e) => e.fmt(f),
            Self::Io(e) => e.fmt(f),
        }
    }
}

impl Error for SaveError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Render(_) => None,
            Self::Io(e) => e.source(),
        }
    }
}

/// The env files' text in `root`; a missing file is `None`.
pub fn read_env_files(root: &Path) -> Result<(Option<String>, Option<String>), WorkspaceIoError> {
    Ok((
        read_if_there(&root.join(SHARED_FILE))?,
        read_if_there(&root.join(PRIVATE_FILE))?,
    ))
}

fn read_if_there(path: &Path) -> Result<Option<String>, WorkspaceIoError> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(context("read", path)(e)),
    }
}

/// Adds `name` to `root/.gitignore` unless a line there names it already.
fn ignore_in_git(root: &Path, name: &str) -> Result<(), WorkspaceIoError> {
    let path = root.join(".gitignore");
    let before = read_if_there(&path)?.unwrap_or_default();
    match with_ignored(&before, name) {
        Some(text) => {
            fs::create_dir_all(root).map_err(context("create directory", root))?;
            fs::write(&path, text).map_err(context("write", &path))
        }
        None => Ok(()),
    }
}

/// `gitignore` with a line for `name` added, or `None` when a line names it already.
fn with_ignored(gitignore: &str, name: &str) -> Option<String> {
    let names = |line: &str| line.trim().trim_start_matches('/') == name;
    if gitignore.lines().any(names) {
        return None;
    }
    let separator = match gitignore.is_empty() || gitignore.ends_with('\n') {
        true => "",
        false => "\n",
    };
    Some(format!("{gitignore}{separator}{name}\n"))
}

/// Writes `path` readable and writable by its owner only, as it holds secrets. A new file
/// is created that way; one made by hand with wider permissions is narrowed. Either way the
/// permissions change while the file is still empty, before a secret is in it.
fn write_owner_only(path: &Path, text: String) -> io::Result<()> {
    use std::io::Write;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)?;
    owner_only(&file)?;
    file.write_all(text.as_bytes())
}

#[cfg(unix)]
fn owner_only(file: &fs::File) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
fn owner_only(_file: &fs::File) -> io::Result<()> {
    Ok(())
}

/// Brings `root` from `before` to `after`: new and changed files first, so a failure never
/// leaves a request only in a file already removed.
fn write(root: &Path, before: &Snapshot, after: &Snapshot) -> Result<(), WorkspaceIoError> {
    for dir in &after.dirs {
        let full = root.join(dir);
        fs::create_dir_all(&full).map_err(context("create directory", &full))?;
    }
    write_changed_files(root, before, after)?;
    for path in before
        .files
        .keys()
        .filter(|p| !after.files.contains_key(*p))
    {
        let full = root.join(path);
        gone(fs::remove_file(&full)).map_err(context("remove", &full))?;
    }
    remove_dropped_dirs(root, before, after)
}

fn write_changed_files(
    root: &Path,
    before: &Snapshot,
    after: &Snapshot,
) -> Result<(), WorkspaceIoError> {
    for (path, file) in &after.files {
        let text = http_file::print(file);
        if before.files.get(path).map(http_file::print).as_ref() == Some(&text) {
            continue;
        }
        let full = root.join(path);
        let parent = full.parent().expect("a file path has a parent");
        fs::create_dir_all(parent).map_err(context("create directory", parent))?;
        fs::write(&full, text).map_err(context("write", &full))?;
    }
    Ok(())
}

/// Removes directories of folders no longer in the tree, deepest first so a parent is
/// empty by the time it is tried. A directory still holding other files stays.
fn remove_dropped_dirs(
    root: &Path,
    before: &Snapshot,
    after: &Snapshot,
) -> Result<(), WorkspaceIoError> {
    for dir in before
        .dirs
        .iter()
        .rev()
        .filter(|d| !after.dirs.contains(*d))
    {
        let full = root.join(dir);
        if is_empty_dir(&full).map_err(context("read directory", &full))? {
            gone(fs::remove_dir(&full)).map_err(context("remove directory", &full))?;
        }
    }
    Ok(())
}

/// A removal of something already gone has done its job.
fn gone(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// Whether `dir` exists and holds nothing. Other files there (notes, scripts) keep it.
fn is_empty_dir(dir: &Path) -> io::Result<bool> {
    match fs::read_dir(dir) {
        Ok(mut entries) => Ok(entries.next().is_none()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::CollectionItem;

    #[test]
    fn a_scanned_name_becomes_a_path_part_by_part() {
        let root = Path::new("root");
        assert_eq!(
            file_path(root, "a/b/c.http"),
            root.join("a").join("b").join("c.http")
        );
        assert_eq!(file_path(root, "c.http"), root.join("c.http"));
    }

    /// A directory that is deleted when dropped.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("reqtuitui-ws-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn put(&self, path: &str, text: &str) {
            let full = self.0.join(path);
            fs::create_dir_all(full.parent().unwrap()).unwrap();
            fs::write(full, text).unwrap();
        }
        fn read(&self, path: &str) -> String {
            fs::read_to_string(self.0.join(path)).unwrap()
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_private_file_is_added_to_gitignore_once() {
        let name = "p.json";
        assert_eq!(with_ignored("", name).as_deref(), Some("p.json\n"));
        assert_eq!(with_ignored("a", name).as_deref(), Some("a\np.json\n"));
        assert_eq!(with_ignored("a\n", name).as_deref(), Some("a\np.json\n"));
        assert_eq!(with_ignored("x\n /p.json \n", name), None);
        assert_eq!(
            with_ignored("p.json.bak\n", name).as_deref(),
            Some("p.json.bak\np.json\n")
        );
    }

    #[test]
    fn saving_environments_writes_only_changed_env_files() {
        let dir = TempDir::new();
        let env = |private: bool| Environment {
            client_certificate: None,
            structured: Default::default(),
            auth: Default::default(),
            id: "dev".into(),
            name: "dev".into(),
            variables: vec![crate::models::EnvVariable {
                key: "k".into(),
                value: "v".into(),
                enabled: true,
                private,
            }],
            accept_invalid_certs: false,
        };
        let workspace = Workspace::new(dir.0.clone(), Snapshot::default(), EnvFiles::default());
        workspace.save_environments(&[env(false)]).unwrap();
        assert_eq!(
            dir.read(SHARED_FILE),
            "{\n  \"dev\": {\n    \"k\": \"v\"\n  }\n}\n"
        );
        assert!(!dir.0.join(PRIVATE_FILE).exists() && !dir.0.join(".gitignore").exists());

        fs::write(dir.0.join(SHARED_FILE), "{\"dev\":{\"k\":\"v\"}}").unwrap();
        workspace.save_environments(&[env(false)]).unwrap();
        assert_eq!(
            dir.read(SHARED_FILE),
            "{\"dev\":{\"k\":\"v\"}}",
            "unchanged, not rewritten"
        );

        fs::write(dir.0.join(".gitignore"), "/http-client.private.env.json\n").unwrap();
        workspace.save_environments(&[env(true)]).unwrap();
        assert_eq!(
            dir.read(PRIVATE_FILE),
            "{\n  \"dev\": {\n    \"k\": \"v\"\n  }\n}\n"
        );
        assert_eq!(dir.read(".gitignore"), "/http-client.private.env.json\n");
    }

    #[test]
    fn missing_env_files_read_as_none_and_an_unreadable_one_is_named() {
        let dir = TempDir::new();
        assert_eq!(read_env_files(&dir.0).unwrap(), (None, None));
        fs::create_dir_all(dir.0.join(SHARED_FILE)).unwrap();
        let err = read_env_files(&dir.0).unwrap_err().to_string();
        assert!(
            err.starts_with("read ") && err.contains(SHARED_FILE),
            "{err}"
        );
    }

    #[test]
    fn scan_finds_http_files_and_skips_hidden_directories() {
        let dir = TempDir::new();
        dir.put("requests.http", "GET /a\n");
        dir.put("api/users.http", "GET /u\n");
        dir.put("api/notes.md", "not a request");
        dir.put(".git/x.http", "GET /hidden\n");
        dir.put("target/y.http", "GET /y\n");

        let files = scan(&dir.0).unwrap();

        assert_eq!(
            files.keys().collect::<Vec<_>>(),
            ["api/users.http", "requests.http", "target/y.http"],
            "inside the workspace folder, any name is a folder"
        );
        assert_eq!(files["api/users.http"], "GET /u\n");
    }

    #[test]
    fn a_missing_workspace_folder_is_empty_and_an_unreadable_one_is_named() {
        let dir = TempDir::new();
        assert!(scan(&dir.0.join("nope")).unwrap().is_empty());

        dir.put("file", "not a directory");
        let not_dir = dir.0.join("file");
        let err = scan(&not_dir).unwrap_err();
        assert!(
            err.to_string()
                .starts_with(&format!("read directory {not_dir:?}: ")),
            "{err}"
        );
        assert!(err.source().is_some());
    }

    #[test]
    fn save_writes_changed_files_and_removes_dropped_ones() {
        let dir = TempDir::new();
        dir.put("keep.http", "### K\nGET /k\n");
        dir.put("old/old.http", "### O\nGET /o\n");
        dir.put("gone/gone.http", "### G\nGET /g\n");
        dir.put("gone/notes.md", "kept, so the directory stays");
        let (mut tree, snapshot, _) = workspace::load("ws", scan(&dir.0).unwrap());
        let workspace = Workspace::new(dir.0.clone(), snapshot, EnvFiles::default());
        let modified = fs::metadata(dir.0.join("keep.http"))
            .unwrap()
            .modified()
            .unwrap();

        // Rename "old" to "new", and drop "gone".
        tree.items
            .retain(|i| !matches!(i, CollectionItem::Folder(f) if f.name == "gone"));
        for item in &mut tree.items {
            if let CollectionItem::Folder(f) = item
                && f.name == "old"
            {
                f.name = "new".into();
            }
        }
        workspace.save(&tree).unwrap();

        assert_eq!(dir.read("new/new.http"), "### O\nGET /o\n");
        assert!(!dir.0.join("old").exists(), "an emptied directory goes");
        assert!(!dir.0.join("gone/gone.http").exists());
        assert!(dir.0.join("gone/notes.md").exists());
        assert_eq!(
            fs::metadata(dir.0.join("keep.http"))
                .unwrap()
                .modified()
                .unwrap(),
            modified,
            "an unchanged file is not written"
        );

        // The snapshot moved on: saving again changes nothing.
        workspace.save(&tree).unwrap();
        assert_eq!(scan(&dir.0).unwrap().len(), 2);
    }

    #[test]
    fn a_tree_that_cannot_be_saved_writes_nothing() {
        let dir = TempDir::new();
        dir.put("a/a.http", "GET /a\n");
        dir.put("b/b.http", "GET /b\n");
        let (mut tree, snapshot, _) = workspace::load("ws", scan(&dir.0).unwrap());
        let workspace = Workspace::new(dir.0.clone(), snapshot, EnvFiles::default());
        for item in &mut tree.items {
            if let CollectionItem::Folder(f) = item {
                f.name = "same".into();
            }
        }

        let err = workspace.save(&tree).unwrap_err();

        assert_eq!(err.to_string(), "two folders would be saved as \"same\"");
        assert!(err.source().is_none());
        assert_eq!(scan(&dir.0).unwrap().len(), 2);
        assert!(!dir.0.join("same").exists());
    }

    #[test]
    fn a_failed_write_names_the_file_and_keeps_the_snapshot() {
        let dir = TempDir::new();
        dir.put("a/a.http", "GET /a\n");
        let (mut tree, snapshot, _) = workspace::load("ws", scan(&dir.0).unwrap());
        let workspace = Workspace::new(dir.0.clone(), snapshot.clone(), EnvFiles::default());
        // A file where the new directory must go makes the write fail.
        dir.put("b", "in the way");
        if let CollectionItem::Folder(f) = &mut tree.items[0] {
            f.name = "b".into();
        }

        let err = workspace.save(&tree).unwrap_err();

        assert!(err.to_string().starts_with("create directory "), "{err}");
        assert!(err.source().is_some());
        assert_eq!(*workspace.snapshot.borrow(), snapshot);
    }

    #[test]
    fn removing_what_is_already_gone_is_done() {
        assert!(gone(Err(io::ErrorKind::NotFound.into())).is_ok());
        assert!(gone(Err(io::ErrorKind::PermissionDenied.into())).is_err());
        assert!(!is_empty_dir(Path::new("/definitely/not/here")).unwrap());
        let dir = TempDir::new();
        dir.put("file", "not a directory");
        assert!(
            is_empty_dir(&dir.0.join("file")).is_err(),
            "only a missing directory counts as not empty"
        );
    }
}
