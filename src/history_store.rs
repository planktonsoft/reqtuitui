//! Request history on disk: one sled database per project, under the user's data
//! directory, never in the project, so it can't be committed. Per project rather than
//! one for all: sled locks its database, and one would stop two projects' apps running.

use std::error::Error;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use crate::history::{self, HistoryEntry, HistoryKey};

/// A history read or write that failed: what was done, to which folder or request, and
/// why.
#[derive(Debug)]
pub struct HistoryError {
    operation: &'static str,
    target: String,
    source: Box<dyn Error + Send + Sync>,
}

impl fmt::Display for HistoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} request history {:?}: {}",
            self.operation, self.target, self.source
        )
    }
}

impl Error for HistoryError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(self.source.as_ref())
    }
}

fn context<E: Error + Send + Sync + 'static>(
    operation: &'static str,
    target: &str,
) -> impl FnOnce(E) -> HistoryError {
    let target = target.to_string();
    move |e| HistoryError {
        operation,
        target,
        source: Box::new(e),
    }
}

/// Where the history of the project at `project` lives under `data_dir`, the user's data
/// directory (e.g. `~/.local/share`).
pub fn project_dir(data_dir: &Path, project: &Path) -> PathBuf {
    let name = history::project_dir_name(&project.to_string_lossy());
    data_dir.join("reqtuitui").join("history").join(name)
}

/// One project's request history.
pub struct HistoryStore {
    db: sled::Db,
}

impl HistoryStore {
    /// Opens (or creates) the history at `dir` for the project at `project`. The app's
    /// data folder is made readable by its owner only, as responses can hold tokens; a
    /// `project` file names the project for anyone browsing it.
    pub fn open(dir: &Path, project: &Path) -> Result<Self, HistoryError> {
        let at = dir.to_string_lossy();
        fs::create_dir_all(dir).map_err(context("create the folder for", &at))?;
        restrict_to_owner(dir).map_err(context("restrict to its owner the folder of", &at))?;
        let note = project.to_string_lossy().into_owned() + "\n";
        fs::write(dir.join("project"), note).map_err(context("name the project of", &at))?;
        let db = sled::open(dir.join("db")).map_err(context("open", &at))?;
        Ok(Self { db })
    }

    /// Adds `entry` to `key`'s history, then drops its oldest entries past
    /// [`history::LIMIT`].
    pub fn record(&self, key: &HistoryKey, entry: &HistoryEntry) -> Result<(), HistoryError> {
        const OP: &str = "save";
        let (prefix, of) = (key.prefix(), key.label());
        // sled's ids only grow, so keys under one prefix sort oldest first.
        let id = self.db.generate_id().map_err(context(OP, &of))?;
        let value = serde_json::to_vec(entry).map_err(context(OP, &of))?;
        self.db
            .insert([prefix.as_slice(), &id.to_be_bytes()].concat(), value)
            .map_err(context(OP, &of))?;
        self.drop_oldest(&prefix, &of)?;
        self.db.flush().map_err(context(OP, &of))?;
        Ok(())
    }

    fn drop_oldest(&self, prefix: &[u8], of: &str) -> Result<(), HistoryError> {
        const OP: &str = "trim";
        let keys: Vec<sled::IVec> = self
            .db
            .scan_prefix(prefix)
            .keys()
            .collect::<Result<_, _>>()
            .map_err(context(OP, of))?;
        for old in &keys[..history::dropped(keys.len())] {
            self.db.remove(old).map_err(context(OP, of))?;
        }
        Ok(())
    }

    /// `key`'s history, newest first.
    pub fn load(&self, key: &HistoryKey) -> Result<Vec<HistoryEntry>, HistoryError> {
        const OP: &str = "read";
        let of = key.label();
        let mut entries = self
            .db
            .scan_prefix(key.prefix())
            .values()
            .map(|value| {
                let value = value.map_err(context(OP, &of))?;
                serde_json::from_slice(&value).map_err(context(OP, &of))
            })
            .collect::<Result<Vec<HistoryEntry>, _>>()?;
        entries.reverse();
        Ok(entries)
    }
}

#[cfg(unix)]
fn restrict_to_owner(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
fn restrict_to_owner(_dir: &Path) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{ApiResponse, HttpMethod};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let dir =
                std::env::temp_dir().join(format!("reqtuitui-history-{}", uuid::Uuid::new_v4()));
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn key(name: &str) -> HistoryKey {
        HistoryKey {
            folders: vec!["api".into()],
            name: name.into(),
        }
    }

    fn entry(body: &str) -> HistoryEntry {
        let response = ApiResponse {
            stream: None,
            messages: None,
            status_code: 200,
            headers: vec![("a".into(), "b".into())],
            body: body.into(),
            duration_ms: 3,
            url: "http://h/".into(),
            raw: None,
        };
        history::entry(HttpMethod::GET, &response, 7)
    }

    #[test]
    fn a_requests_history_reads_back_newest_first_and_apart_from_others() {
        let dir = TempDir::new();
        let store = HistoryStore::open(&dir.0, Path::new("/p")).unwrap();
        store.record(&key("one"), &entry("1")).unwrap();
        store.record(&key("two"), &entry("other")).unwrap();
        store.record(&key("one"), &entry("2")).unwrap();
        assert_eq!(store.load(&key("one")).unwrap(), [entry("2"), entry("1")]);
        assert_eq!(store.load(&key("on")).unwrap(), []);
        drop(store);

        let reopened =
            crate::test_support::unlocked(|| HistoryStore::open(&dir.0, Path::new("/p"))).unwrap();
        assert_eq!(reopened.load(&key("two")).unwrap(), [entry("other")]);
        assert_eq!(fs::read_to_string(dir.0.join("project")).unwrap(), "/p\n");
    }

    #[test]
    fn past_the_limit_the_oldest_are_dropped() {
        let dir = TempDir::new();
        let store = HistoryStore::open(&dir.0, Path::new("/p")).unwrap();
        for n in 0..history::LIMIT + 3 {
            store.record(&key("one"), &entry(&n.to_string())).unwrap();
        }
        let kept = store.load(&key("one")).unwrap();
        assert_eq!(kept.len(), history::LIMIT);
        assert_eq!(kept[0].response.body, (history::LIMIT + 2).to_string());
        assert_eq!(kept[history::LIMIT - 1].response.body, "3");
    }

    #[test]
    fn an_unreadable_entry_is_an_error_naming_the_operation() {
        let dir = TempDir::new();
        let store = HistoryStore::open(&dir.0, Path::new("/p")).unwrap();
        store
            .db
            .insert(key("one").prefix(), b"not json".to_vec())
            .unwrap();
        let err = store.load(&key("one")).unwrap_err();
        assert!(
            err.to_string()
                .starts_with("read request history \"api/one\": "),
            "{err}"
        );
        assert!(err.source().is_some());
    }

    #[test]
    fn a_folder_that_cannot_be_made_is_an_error() {
        let dir = TempDir::new();
        fs::create_dir_all(&dir.0).unwrap();
        let file = dir.0.join("a-file");
        fs::write(&file, "").unwrap();
        let err = HistoryStore::open(&file.join("history"), Path::new("/p"))
            .err()
            .unwrap();
        let message = err.to_string();
        let target = format!("{:?}", file.join("history").to_string_lossy());
        assert!(
            message.starts_with(&format!("create the folder for request history {target}: ")),
            "{message}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_history_folder_is_readable_by_its_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new();
        let _store = HistoryStore::open(&dir.0, Path::new("/p")).unwrap();
        let mode = fs::metadata(&dir.0).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    #[test]
    fn each_project_has_its_own_folder_under_the_data_directory() {
        let dir = project_dir(Path::new("/data"), Path::new("/home/me/api"));
        assert!(dir.starts_with("/data/reqtuitui/history"));
        assert!(
            dir.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("api-")
        );
    }
}
