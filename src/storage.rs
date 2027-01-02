use crate::cookies::{CookieJar, StoredCookie};
use crate::models::{ApiRequest, Collection, Environment};
use crate::value_lists::Variables;
use serde::{Deserialize, Serialize};
use sled::{Db, IVec, Tree};
use std::{
    collections::{BTreeMap, HashMap},
    error::Error,
    fmt,
};

/// A storage failure, naming the operation and the key it was working on.
/// Keeps the sled or serde error as its source so the cause chain survives.
#[derive(Debug)]
pub struct StorageError {
    operation: &'static str,
    key: String,
    source: Box<dyn Error + Send + Sync>,
}

impl fmt::Display for StorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {:?}: {}", self.operation, self.key, self.source)
    }
}

impl Error for StorageError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(self.source.as_ref())
    }
}

/// Adapts any sled or serde error into a `StorageError` for `map_err`.
fn context<E: Error + Send + Sync + 'static>(
    operation: &'static str,
    key: &str,
) -> impl FnOnce(E) -> StorageError {
    let key = key.to_string();
    move |e| StorageError {
        operation,
        key,
        source: Box::new(e),
    }
}

const COOKIE_JAR_KEY: &str = "cookie_jar";
/// Before the jar's version 1, cookies were a flat `name -> value` map with no host.
const LEGACY_COOKIES_KEY: &str = "global_cookies";
const COOKIE_JAR_VERSION: u32 = 1;

/// The saved form of the cookie jar. `version` lets a later format migrate it.
#[derive(Serialize, Deserialize)]
struct CookieJarRecord {
    version: u32,
    cookies: Vec<StoredCookie>,
}

const GLOBALS_KEY: &str = "globals";
/// The format that holds lists and objects; version 1 held only text, and reads the same.
const GLOBALS_VERSION: u32 = 2;
/// Written while every global is text, so an older reqtuitui still reads it.
const TEXT_GLOBALS_VERSION: u32 = 1;

/// The saved form of the app's globals. `version` lets a later format migrate it.
#[derive(Serialize, Deserialize)]
struct GlobalsRecord {
    version: u32,
    globals: Variables,
}

/// The error for a record at `key` in a format `version` this build can't read.
fn unsupported(operation: &'static str, key: &str, version: u32, expected: u32) -> StorageError {
    StorageError {
        operation,
        key: key.to_string(),
        source: format!("format version {version} is not supported (expected {expected})").into(),
    }
}

/// Puts a `.gitignore` of `*` in the database folder, so git skips the folder in any
/// project without an entry in the project's own `.gitignore`: the database holds cookies.
/// One that is there already is left as it is.
fn ignore_in_git(path: &str) -> std::io::Result<()> {
    let file = std::path::Path::new(path).join(".gitignore");
    match std::fs::exists(&file)? {
        true => Ok(()),
        false => std::fs::write(
            file,
            "# Written by reqtuitui: its database stays out of git.\n*\n",
        ),
    }
}

/// Cookies and saved auth headers live in the database, so only its owner may open it.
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
    #[allow(
        dead_code,
        reason = "kept for a planned request history view; nothing calls it yet"
    )]
    requests_tree: Tree,
    collections_tree: Tree,
    environments_tree: Tree,
}

impl StorageManager {
    /// The tree the collections, cookies and globals are kept in, for a test to write what
    /// an older version or a damaged file left there, through the one open database.
    #[cfg(test)]
    pub fn raw_collections(&self) -> &Tree {
        &self.collections_tree
    }

    /// Opens or creates a new sled database at the given path, readable by its owner only
    pub fn new(path: &str) -> Result<Self, StorageError> {
        let db = sled::open(path).map_err(context("open database", path))?;
        restrict_to_owner(path).map_err(context("restrict database to its owner", path))?;
        ignore_in_git(path).map_err(context("keep database out of git", path))?;

        // Create isolated namespaces (trees) for different data types
        let open_tree = |name: &str| {
            db.open_tree(name)
                .map_err(context("open database tree", &format!("{path}/{name}")))
        };
        let requests_tree = open_tree("requests")?;
        let collections_tree = open_tree("collections")?;
        let environments_tree = open_tree("environments")?;

        Ok(Self {
            _db: db,
            requests_tree,
            collections_tree,
            environments_tree,
        })
    }

    // --- ENVIRONMENT STORAGE ---

    /// Environments are saved in env files now (ADR 0001); only tests still write the old
    /// record, to set up the one-time move to files.
    #[cfg(test)]
    pub fn save_environment(&self, env: &Environment) -> Result<(), StorageError> {
        const OP: &str = "save environment";
        let value = serde_json::to_vec(env).map_err(context(OP, &env.id))?;
        self.environments_tree
            .insert(env.id.as_bytes(), value)
            .map_err(context(OP, &env.id))?;
        self.environments_tree
            .flush()
            .map_err(context(OP, &env.id))?;

        Ok(())
    }

    #[allow(
        dead_code,
        reason = "kept for environment lookup by id; nothing calls it yet"
    )]
    pub fn get_environment(&self, id: &str) -> Result<Option<Environment>, StorageError> {
        const OP: &str = "load environment";
        let found = self
            .environments_tree
            .get(id.as_bytes())
            .map_err(context(OP, id))?;
        found
            .map(|bytes| serde_json::from_slice(&bytes).map_err(context(OP, id)))
            .transpose()
    }

    /// Removes every environment, once they are moved to env files.
    pub fn remove_environments(&self) -> Result<(), StorageError> {
        const OP: &str = "remove environments";
        let where_ = "<environments tree>";
        self.environments_tree
            .clear()
            .map_err(context(OP, where_))?;
        self.environments_tree
            .flush()
            .map_err(context(OP, where_))?;
        Ok(())
    }

    /// The environments saved by versions before env files, if any are still here.
    pub fn get_all_environments(&self) -> Result<Vec<Environment>, StorageError> {
        const OP: &str = "load environment";
        self.environments_tree
            .iter()
            .map(|item| {
                let (key, value) = item.map_err(context(OP, "<environments tree>"))?;
                let key = String::from_utf8_lossy(&key);
                serde_json::from_slice(&value).map_err(context(OP, &key))
            })
            .collect()
    }

    // --- COLLECTION STORAGE ---

    /// Requests are saved as `.http` files now (ADR 0001); only tests still write the old
    /// record, to set up the one-time move to files.
    #[cfg(test)]
    pub fn save_collection(&self, collection: &Collection) -> Result<(), StorageError> {
        const OP: &str = "save collection";
        let id = &collection.id;
        let value = serde_json::to_vec(collection).map_err(context(OP, id))?;
        self.collections_tree
            .insert(id.as_bytes(), value)
            .map_err(context(OP, id))?;
        self.collections_tree.flush().map_err(context(OP, id))?;

        Ok(())
    }

    /// The workspace saved by versions before `.http` files, if it is still here.
    pub fn get_collection(&self, id: &str) -> Result<Option<Collection>, StorageError> {
        const OP: &str = "load collection";
        let found = self
            .collections_tree
            .get(id.as_bytes())
            .map_err(context(OP, id))?;
        found
            .map(|bytes| serde_json::from_slice(&bytes).map_err(context(OP, id)))
            .transpose()
    }

    /// Removes the old workspace record, once its requests are saved as files.
    pub fn remove_collection(&self, id: &str) -> Result<(), StorageError> {
        const OP: &str = "remove collection";
        self.collections_tree
            .remove(id.as_bytes())
            .map_err(context(OP, id))?;
        self.collections_tree.flush().map_err(context(OP, id))?;
        Ok(())
    }

    /// Serializes an ApiRequest to JSON and saves it to sled
    #[allow(
        dead_code,
        reason = "kept for a planned request history view; nothing calls it yet"
    )]
    pub fn save_request(&self, request: &ApiRequest) -> Result<(), StorageError> {
        const OP: &str = "save request";
        let id = &request.id;
        let value = serde_json::to_vec(request).map_err(context(OP, id))?;
        self.requests_tree
            .insert(id.as_bytes(), value)
            .map_err(context(OP, id))?;
        self.requests_tree.flush().map_err(context(OP, id))?;
        Ok(())
    }

    /// Retrieves an ApiRequest by its ID and deserializes it back into a Rust struct
    #[allow(
        dead_code,
        reason = "kept for a planned request history view; nothing calls it yet"
    )]
    pub fn get_request(&self, id: &str) -> Result<Option<ApiRequest>, StorageError> {
        const OP: &str = "load request";
        let found = self
            .requests_tree
            .get(id.as_bytes())
            .map_err(context(OP, id))?;
        found
            .map(|bytes| serde_json::from_slice(&bytes).map_err(context(OP, id)))
            .transpose()
    }

    /// Fetches all saved requests (great for a sidebar history view)
    #[allow(
        dead_code,
        reason = "kept for a planned request history view; nothing calls it yet"
    )]
    pub fn get_all_requests(&self) -> Result<Vec<ApiRequest>, StorageError> {
        const OP: &str = "load request";
        self.requests_tree
            .iter()
            .map(|item| {
                let (key, value) = item.map_err(context(OP, "<requests tree>"))?;
                let key = String::from_utf8_lossy(&key);
                serde_json::from_slice(&value).map_err(context(OP, &key))
            })
            .collect()
    }

    #[allow(
        dead_code,
        reason = "kept for a planned request history view; nothing calls it yet"
    )]
    pub fn delete_request(&self, id: &str) -> Result<Option<IVec>, StorageError> {
        self.requests_tree
            .remove(id.as_bytes())
            .map_err(context("delete request", id))
    }

    /// The saved cookie jar, or an empty one if none was saved.
    pub fn load_cookie_jar(&self) -> Result<CookieJar, StorageError> {
        const OP: &str = "load cookies";
        let found = self
            .collections_tree
            .get(COOKIE_JAR_KEY)
            .map_err(context(OP, COOKIE_JAR_KEY))?;
        let Some(data) = found else {
            return Ok(CookieJar::default());
        };
        let record: CookieJarRecord =
            serde_json::from_slice(&data).map_err(context(OP, COOKIE_JAR_KEY))?;
        if record.version != COOKIE_JAR_VERSION {
            let version = record.version;
            return Err(unsupported(OP, COOKIE_JAR_KEY, version, COOKIE_JAR_VERSION));
        }
        Ok(CookieJar::from_cookies(record.cookies))
    }

    pub fn save_cookie_jar(&self, jar: &CookieJar) -> Result<(), StorageError> {
        const OP: &str = "save cookies";
        let record = CookieJarRecord {
            version: COOKIE_JAR_VERSION,
            cookies: jar.cookies().to_vec(),
        };
        let data = serde_json::to_vec(&record).map_err(context(OP, COOKIE_JAR_KEY))?;
        self.collections_tree
            .insert(COOKIE_JAR_KEY, data)
            .map_err(context(OP, COOKIE_JAR_KEY))?;
        // Flush like every other save: without it a crash loses the cookie jar.
        self.collections_tree
            .flush()
            .map_err(context(OP, COOKIE_JAR_KEY))?;
        Ok(())
    }

    /// The globals the app saved for this project, or none if it saved none.
    pub fn load_globals(&self) -> Result<Variables, StorageError> {
        const OP: &str = "load globals";
        let found = (self.collections_tree.get(GLOBALS_KEY)).map_err(context(OP, GLOBALS_KEY))?;
        let Some(data) = found else {
            return Ok(BTreeMap::new());
        };
        let record: GlobalsRecord =
            serde_json::from_slice(&data).map_err(context(OP, GLOBALS_KEY))?;
        match record.version {
            TEXT_GLOBALS_VERSION | GLOBALS_VERSION => Ok(record.globals),
            version => Err(unsupported(OP, GLOBALS_KEY, version, GLOBALS_VERSION)),
        }
    }

    /// Saves `globals` as this project's, in place of those saved before.
    pub fn save_globals(&self, globals: &Variables) -> Result<(), StorageError> {
        const OP: &str = "save globals";
        let record = GlobalsRecord {
            version: match globals.values().all(serde_json::Value::is_string) {
                true => TEXT_GLOBALS_VERSION,
                false => GLOBALS_VERSION,
            },
            globals: globals.clone(),
        };
        let data = serde_json::to_vec(&record).map_err(context(OP, GLOBALS_KEY))?;
        (self.collections_tree.insert(GLOBALS_KEY, data)).map_err(context(OP, GLOBALS_KEY))?;
        // Flushed as the cookie jar is: a crash right after a login keeps its token.
        (self.collections_tree.flush()).map_err(context(OP, GLOBALS_KEY))?;
        Ok(())
    }

    /// Removes cookies saved before they were bound to hosts, returning their names.
    ///
    /// They can't be migrated: nothing records which host set them, and sending them to
    /// every host was the bug. The caller tells the user to add them again.
    pub fn take_legacy_cookie_names(&self) -> Result<Vec<String>, StorageError> {
        const OP: &str = "remove old cookies";
        let found = self
            .collections_tree
            .get(LEGACY_COOKIES_KEY)
            .map_err(context(OP, LEGACY_COOKIES_KEY))?;
        let Some(data) = found else {
            return Ok(Vec::new());
        };
        // Read before removing, so a corrupt entry is reported and left in place.
        let legacy: HashMap<String, String> =
            serde_json::from_slice(&data).map_err(context(OP, LEGACY_COOKIES_KEY))?;
        self.collections_tree
            .remove(LEGACY_COOKIES_KEY)
            .map_err(context(OP, LEGACY_COOKIES_KEY))?;
        self.collections_tree
            .flush()
            .map_err(context(OP, LEGACY_COOKIES_KEY))?;
        let mut names: Vec<String> = legacy.into_keys().collect();
        names.sort();
        Ok(names)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{BodyType, EnvVariable, HttpMethod, RequestBody};

    /// A StorageManager on a fresh directory that is deleted when the guard drops.
    struct TempStorage {
        storage: StorageManager,
        dir: std::path::PathBuf,
    }

    impl Drop for TempStorage {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn temp_storage() -> TempStorage {
        let dir = std::env::temp_dir().join(format!("reqtuitui-test-{}", uuid::Uuid::new_v4()));
        let storage = StorageManager::new(dir.to_str().unwrap()).unwrap();
        TempStorage { storage, dir }
    }

    fn env(id: &str) -> Environment {
        Environment {
            client_certificate: None,
            structured: Default::default(),
            auth: Default::default(),
            accept_invalid_certs: false,
            id: id.to_string(),
            name: format!("env {id}"),
            variables: vec![EnvVariable {
                key: "base".to_string(),
                value: "http://x".to_string(),
                enabled: true,
                private: false,
            }],
        }
    }

    fn request(id: &str) -> ApiRequest {
        ApiRequest {
            in_place: Default::default(),
            imports: vec![],
            id: id.to_string(),
            name: format!("req {id}"),
            url: "http://x".to_string(),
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

    #[test]
    fn environments_round_trip() {
        let t = temp_storage();
        assert!(t.storage.get_environment("a").unwrap().is_none());
        t.storage.save_environment(&env("a")).unwrap();
        t.storage.save_environment(&env("b")).unwrap();

        assert_eq!(
            t.storage.get_environment("a").unwrap().unwrap().name,
            "env a"
        );
        let mut ids: Vec<_> = t
            .storage
            .get_all_environments()
            .unwrap()
            .into_iter()
            .map(|e| e.id)
            .collect();
        ids.sort();
        assert_eq!(ids, ["a", "b"]);
    }

    #[test]
    fn collections_round_trip() {
        let t = temp_storage();
        assert!(t.storage.get_collection("c").unwrap().is_none());
        let collection = Collection {
            id: "c".to_string(),
            name: "Coll".to_string(),
            description: None,
            items: vec![],
        };
        t.storage.save_collection(&collection).unwrap();
        assert_eq!(t.storage.get_collection("c").unwrap().unwrap().name, "Coll");
    }

    #[test]
    fn requests_round_trip_and_delete() {
        let t = temp_storage();
        assert!(t.storage.get_request("r").unwrap().is_none());
        t.storage.save_request(&request("r")).unwrap();
        t.storage.save_request(&request("s")).unwrap();

        assert_eq!(t.storage.get_request("r").unwrap().unwrap().name, "req r");
        assert_eq!(t.storage.get_all_requests().unwrap().len(), 2);

        assert!(t.storage.delete_request("r").unwrap().is_some());
        assert!(t.storage.get_request("r").unwrap().is_none());
        assert_eq!(t.storage.get_all_requests().unwrap().len(), 1);
    }

    #[test]
    fn cookie_jar_default_empty_then_round_trip() {
        let t = temp_storage();
        assert_eq!(t.storage.load_cookie_jar().unwrap(), CookieJar::default());
        let url = reqwest::Url::parse("https://api.example.com/").unwrap();
        let cookie = crate::cookies::parse_set_cookie("sid=1", &url, 0).unwrap();
        let jar = CookieJar::default().store(cookie, 0);
        t.storage.save_cookie_jar(&jar).unwrap();
        assert_eq!(t.storage.load_cookie_jar().unwrap(), jar);
    }

    #[test]
    fn globals_are_none_until_saved_then_read_back_as_saved() {
        let t = temp_storage();
        assert_eq!(t.storage.load_globals().unwrap(), BTreeMap::new());
        let globals = BTreeMap::from([("token".into(), "t-1".into()), ("n".into(), "".into())]);
        t.storage.save_globals(&globals).unwrap();
        assert_eq!(t.storage.load_globals().unwrap(), globals);
        t.storage.save_globals(&BTreeMap::new()).unwrap();
        assert_eq!(t.storage.load_globals().unwrap(), BTreeMap::new());
    }

    #[test]
    fn globals_with_a_list_are_saved_as_version_2_and_text_alone_as_1() {
        let t = temp_storage();
        let list = serde_json::json!([{"id": 1}]);
        for (value, version) in [("t-1".into(), 1), (list, 2)] {
            let globals = BTreeMap::from([("a".into(), "x".into()), ("v".into(), value)]);
            t.storage.save_globals(&globals).unwrap();
            assert_eq!(t.storage.load_globals().unwrap(), globals);
            let data = t.storage.collections_tree.get(GLOBALS_KEY).unwrap();
            let saved: serde_json::Value = serde_json::from_slice(&data.unwrap()).unwrap();
            assert_eq!(saved["version"], version);
        }
    }

    #[test]
    fn globals_in_an_unknown_version_or_unreadable_are_an_error() {
        let t = temp_storage();
        let insert = |data: &[u8]| {
            (t.storage
                .collections_tree
                .insert(GLOBALS_KEY, data.to_vec()))
            .unwrap();
        };
        insert(br#"{"version":3,"globals":{}}"#);
        assert_eq!(
            t.storage.load_globals().unwrap_err().to_string(),
            "load globals \"globals\": format version 3 is not supported (expected 2)"
        );
        insert(b"not json");
        let err = t.storage.load_globals().unwrap_err().to_string();
        assert!(err.starts_with("load globals \"globals\": "), "{err}");
    }

    #[test]
    fn an_unknown_cookie_jar_version_is_an_error() {
        let t = temp_storage();
        t.storage
            .collections_tree
            .insert(COOKIE_JAR_KEY, br#"{"version":99,"cookies":[]}"#.to_vec())
            .unwrap();

        let err = t.storage.load_cookie_jar().unwrap_err();

        assert_eq!(
            err.to_string(),
            "load cookies \"cookie_jar\": format version 99 is not supported (expected 1)"
        );
    }

    #[test]
    fn old_cookies_are_removed_once_and_their_names_returned() {
        let t = temp_storage();
        assert!(t.storage.take_legacy_cookie_names().unwrap().is_empty());
        t.storage
            .collections_tree
            .insert(LEGACY_COOKIES_KEY, br#"{"sid":"secret","a":"1"}"#.to_vec())
            .unwrap();

        assert_eq!(t.storage.take_legacy_cookie_names().unwrap(), ["a", "sid"]);
        assert!(t.storage.take_legacy_cookie_names().unwrap().is_empty());
    }

    #[test]
    fn corrupt_old_cookies_are_an_error_and_kept() {
        let t = temp_storage();
        t.storage
            .collections_tree
            .insert(LEGACY_COOKIES_KEY, b"[]".to_vec())
            .unwrap();

        let err = t.storage.take_legacy_cookie_names().unwrap_err();

        assert!(
            err.to_string()
                .starts_with("remove old cookies \"global_cookies\": ")
        );
        assert!(
            t.storage
                .collections_tree
                .get(LEGACY_COOKIES_KEY)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn the_database_folder_ignores_itself_in_git() {
        let t = temp_storage();
        let ignore = std::path::Path::new(&t.dir).join(".gitignore");
        assert!(std::fs::read_to_string(&ignore).unwrap().ends_with("\n*\n"));

        std::fs::write(&ignore, "mine\n").unwrap();
        ignore_in_git(t.dir.to_str().unwrap()).unwrap();
        assert_eq!(std::fs::read_to_string(&ignore).unwrap(), "mine\n", "kept");
    }

    #[cfg(unix)]
    #[test]
    fn the_database_is_readable_by_its_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let t = temp_storage();
        let mode = std::fs::metadata(&t.dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    #[test]
    fn get_request_rejects_corrupt_bytes() {
        let t = temp_storage();
        t.storage.requests_tree.insert(b"bad", b"not json").unwrap();
        assert!(t.storage.get_request("bad").is_err());
    }

    #[test]
    fn corrupt_collection_is_an_error_naming_operation_and_key() {
        let t = temp_storage();
        t.storage
            .collections_tree
            .insert("root_workspace", b"not json".to_vec())
            .unwrap();

        let err = t.storage.get_collection("root_workspace").unwrap_err();

        assert!(
            err.to_string()
                .starts_with("load collection \"root_workspace\": ")
        );
        assert!(err.source().unwrap().is::<serde_json::Error>());
    }

    #[test]
    fn corrupt_environment_is_an_error_naming_its_key() {
        let t = temp_storage();
        t.storage
            .environments_tree
            .insert("env_1", b"{".to_vec())
            .unwrap();

        let err = t.storage.get_all_environments().unwrap_err();

        assert!(err.to_string().starts_with("load environment \"env_1\": "));
    }

    #[test]
    fn corrupt_cookies_are_an_error() {
        let t = temp_storage();
        t.storage
            .collections_tree
            .insert(COOKIE_JAR_KEY, b"[]".to_vec())
            .unwrap();

        let err = t.storage.load_cookie_jar().unwrap_err();

        assert!(err.to_string().starts_with("load cookies \"cookie_jar\": "));
    }

    #[test]
    fn missing_data_loads_as_empty_not_error() {
        let t = temp_storage();

        assert!(
            t.storage
                .get_collection("root_workspace")
                .unwrap()
                .is_none()
        );
        assert!(t.storage.get_all_environments().unwrap().is_empty());
        assert_eq!(t.storage.load_cookie_jar().unwrap(), CookieJar::default());
    }

    #[test]
    fn opening_a_path_that_is_a_file_names_the_path() {
        let file = std::env::temp_dir().join(format!("reqtuitui-file-{}", uuid::Uuid::new_v4()));
        std::fs::write(&file, b"not a database").unwrap();
        let path = file.to_str().unwrap();

        let err = StorageManager::new(path).err().unwrap();
        let _ = std::fs::remove_file(&file); // best-effort test cleanup

        assert!(
            err.to_string()
                .starts_with(&format!("open database {path:?}: "))
        );
    }

    #[test]
    fn a_collection_saved_with_the_old_script_and_query_fields_still_loads() {
        let store = temp_storage();
        // As saved by a version that still had `pre_script`/`post_script` and the never-used
        // `query_params` (the URL now holds the query).
        let old = br#"{"id":"root_workspace","name":"My Workspace","description":null,
            "items":[{"Request":{"id":"1","name":"Get","url":"http://a","method":"GET",
            "headers":{},"query_params":{},"body":{"body_type":"None","content":null},
            "pre_script":"print(1)","post_script":null}}]}"#;
        store
            .storage
            .collections_tree
            .insert("root_workspace", old.to_vec())
            .unwrap();

        let collection = store
            .storage
            .get_collection("root_workspace")
            .unwrap()
            .unwrap();

        assert_eq!(collection.items.len(), 1);
    }

    #[test]
    fn an_environment_saved_before_the_certificate_setting_loads_with_checks_on() {
        let t = temp_storage();
        // As saved by a version without `accept_invalid_certs`.
        let old = br#"{"id":"env_1","name":"Prod","variables":[]}"#;
        t.storage
            .environments_tree
            .insert("env_1", old.to_vec())
            .unwrap();

        let envs = t.storage.get_all_environments().unwrap();

        assert_eq!(envs.len(), 1);
        assert!(!envs[0].accept_invalid_certs);
    }
}
