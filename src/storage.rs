use crate::cookies::{CookieJar, StoredCookie};
use crate::models::{Collection, Environment};
use serde::{Deserialize, Serialize};
use sled::{Db, Tree};
use std::{collections::HashMap, error::Error, fmt};

const COOKIE_JAR_KEY: &str = "cookie_jar";
/// Before version 1, cookies were a flat `name -> value` map with no host.
const LEGACY_COOKIES_KEY: &str = "global_cookies";
const COOKIE_JAR_VERSION: u32 = 1;

/// The saved form of the cookie jar. `version` lets a later format migrate it.
#[derive(Serialize, Deserialize)]
struct CookieJarRecord {
    version: u32,
    cookies: Vec<StoredCookie>,
}

/// A storage operation that failed, with its cause.
#[derive(Debug)]
pub struct StorageError {
    operation: String,
    source: Box<dyn Error>,
}

impl StorageError {
    fn new(operation: impl Into<String>, source: impl Into<Box<dyn Error>>) -> Self {
        Self {
            operation: operation.into(),
            source: source.into(),
        }
    }
}

impl fmt::Display for StorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.operation, self.source)
    }
}

impl Error for StorageError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(self.source.as_ref())
    }
}

/// Cookies and saved auth headers live in the database, so only the owner may open it.
#[cfg(unix)]
fn restrict_to_owner(path: &str) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
fn restrict_to_owner(_path: &str) -> std::io::Result<()> {
    Ok(())
}

pub struct StorageManager {
    _db: Db, // Keep the root db alive
    collections_tree: Tree,
    environments_tree: Tree,
}

impl StorageManager {
    /// Opens or creates a new sled database at the given path, readable by the owner only
    pub fn new(path: &str) -> Result<Self, StorageError> {
        let db = sled::open(path)
            .map_err(|e| StorageError::new(format!("open database at {path:?}"), e))?;
        restrict_to_owner(path).map_err(|e| {
            StorageError::new(format!("restrict database at {path:?} to its owner"), e)
        })?;

        // Create isolated namespaces (trees) for different data types
        let open_tree = |name: &str| {
            db.open_tree(name)
                .map_err(|e| StorageError::new(format!("open {name} in {path:?}"), e))
        };
        let collections_tree = open_tree("collections")?;
        let environments_tree = open_tree("environments")?;

        Ok(Self {
            _db: db,
            collections_tree,
            environments_tree,
        })
    }

    // --- ENVIRONMENT STORAGE ---

    pub fn save_environment(&self, env: &Environment) -> Result<(), Box<dyn Error>> {
        let value = serde_json::to_vec(env)?;
        self.environments_tree.insert(env.id.as_bytes(), value)?;
        self.environments_tree.flush()?;

        Ok(())
    }

    pub fn get_all_environments(&self) -> Result<Vec<Environment>, Box<dyn Error>> {
        let mut envs = Vec::new();

        // Iterate over the environments tree namespace
        for item in self.environments_tree.iter() {
            let (_, value) = item?;
            let env: Environment = serde_json::from_slice(&value)?;
            envs.push(env);
        }

        Ok(envs)
    }

    // --- COLLECTION STORAGE ---

    pub fn save_collection(&self, collection: &Collection) -> Result<(), Box<dyn Error>> {
        let value = serde_json::to_vec(collection)?;
        self.collections_tree
            .insert(collection.id.as_bytes(), value)?;
        self.collections_tree.flush()?;

        Ok(())
    }

    pub fn get_collection(&self, id: &str) -> Result<Option<Collection>, Box<dyn Error>> {
        if let Some(bytes) = self.collections_tree.get(id.as_bytes())? {
            Ok(Some(serde_json::from_slice(&bytes)?))
        } else {
            Ok(None)
        }
    }

    /// The saved cookie jar, or an empty one if none was saved.
    pub fn load_cookie_jar(&self) -> Result<CookieJar, StorageError> {
        let Some(data) = self
            .collections_tree
            .get(COOKIE_JAR_KEY)
            .map_err(|e| StorageError::new("read cookie jar", e))?
        else {
            return Ok(CookieJar::default());
        };
        let record: CookieJarRecord =
            serde_json::from_slice(&data).map_err(|e| StorageError::new("decode cookie jar", e))?;
        if record.version != COOKIE_JAR_VERSION {
            return Err(StorageError::new(
                "decode cookie jar",
                format!(
                    "format version {} is not supported (expected {COOKIE_JAR_VERSION})",
                    record.version
                ),
            ));
        }
        Ok(CookieJar::from_cookies(record.cookies))
    }

    pub fn save_cookie_jar(&self, jar: &CookieJar) -> Result<(), StorageError> {
        let record = CookieJarRecord {
            version: COOKIE_JAR_VERSION,
            cookies: jar.cookies().to_vec(),
        };
        let data =
            serde_json::to_vec(&record).map_err(|e| StorageError::new("encode cookie jar", e))?;
        self.collections_tree
            .insert(COOKIE_JAR_KEY, data)
            .and_then(|_| self.collections_tree.flush())
            .map_err(|e| StorageError::new("write cookie jar", e))?;
        Ok(())
    }

    /// Remove cookies saved before they were bound to hosts, returning their names.
    ///
    /// They can't be migrated: nothing records which host set them, and sending
    /// them everywhere was the bug. The caller tells the user to re-add them.
    pub fn take_legacy_cookie_names(&self) -> Result<Vec<String>, StorageError> {
        let Some(data) = self
            .collections_tree
            .remove(LEGACY_COOKIES_KEY)
            .map_err(|e| StorageError::new("remove legacy cookies", e))?
        else {
            return Ok(Vec::new());
        };
        let legacy: HashMap<String, String> = serde_json::from_slice(&data)
            .map_err(|e| StorageError::new("decode legacy cookies", e))?;
        self.collections_tree
            .flush()
            .map_err(|e| StorageError::new("remove legacy cookies", e))?;
        let mut names: Vec<String> = legacy.into_keys().collect();
        names.sort();
        Ok(names)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cookies::parse_set_cookie;
    use reqwest::Url;

    /// A fresh database directory under the system temp dir.
    fn temp_db() -> (StorageManager, String) {
        let path = std::env::temp_dir()
            .join(format!("reqtuitui-test-{}", uuid::Uuid::new_v4()))
            .to_string_lossy()
            .into_owned();
        (StorageManager::new(&path).unwrap(), path)
    }

    #[test]
    fn cookie_jar_round_trips() {
        let (storage, path) = temp_db();
        assert_eq!(storage.load_cookie_jar().unwrap(), CookieJar::default());
        let url = Url::parse("https://api.example.com/").unwrap();
        let jar = CookieJar::default().store(parse_set_cookie("a=1", &url, 0).unwrap(), 0);
        storage.save_cookie_jar(&jar).unwrap();
        assert_eq!(storage.load_cookie_jar().unwrap(), jar);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn unknown_cookie_jar_version_is_an_error() {
        let (storage, path) = temp_db();
        storage
            .collections_tree
            .insert(COOKIE_JAR_KEY, br#"{"version":99,"cookies":[]}"#.to_vec())
            .unwrap();
        let err = storage.load_cookie_jar().unwrap_err();
        assert!(err.to_string().contains("version 99"), "{err}");
        storage
            .collections_tree
            .insert(COOKIE_JAR_KEY, b"not json".to_vec())
            .unwrap();
        let err = storage.load_cookie_jar().unwrap_err();
        assert!(err.to_string().starts_with("decode cookie jar"), "{err}");
        assert!(err.source().is_some());
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn legacy_cookies_are_removed_once() {
        let (storage, path) = temp_db();
        assert!(storage.take_legacy_cookie_names().unwrap().is_empty());
        storage
            .collections_tree
            .insert(LEGACY_COOKIES_KEY, br#"{"sid":"secret","a":"1"}"#.to_vec())
            .unwrap();
        assert_eq!(storage.take_legacy_cookie_names().unwrap(), ["a", "sid"]);
        assert!(storage.take_legacy_cookie_names().unwrap().is_empty());
        std::fs::remove_dir_all(path).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn database_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let (_storage, path) = temp_db();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn open_errors_name_the_path() {
        let err = StorageManager::new("/proc/no-such-dir/db").err().unwrap();
        assert!(err.to_string().contains("/proc/no-such-dir/db"), "{err}");
    }
}
