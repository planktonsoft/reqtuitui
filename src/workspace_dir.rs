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

use crate::http_file;
use crate::models::Collection;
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
    /// changes this.
    snapshot: RefCell<Snapshot>,
}

impl Workspace {
    pub fn new(root: PathBuf, snapshot: Snapshot) -> Self {
        Self {
            root,
            snapshot: RefCell::new(snapshot),
        }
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
        let workspace = Workspace::new(dir.0.clone(), snapshot);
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
        let workspace = Workspace::new(dir.0.clone(), snapshot);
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
        let workspace = Workspace::new(dir.0.clone(), snapshot.clone());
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
