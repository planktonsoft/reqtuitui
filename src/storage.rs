use crate::models::{ApiRequest, Collection, Environment};
use sled::{Db, IVec, Tree};
use std::{collections::HashMap, error::Error, fmt};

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

const GLOBAL_COOKIES_KEY: &str = "global_cookies";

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
    /// Opens or creates a new sled database at the given path
    pub fn new(path: &str) -> Result<Self, StorageError> {
        let db = sled::open(path).map_err(context("open database", path))?;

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

    pub fn get_global_cookies(&self) -> Result<HashMap<String, String>, StorageError> {
        const OP: &str = "load cookies";
        let found = self
            .collections_tree
            .get(GLOBAL_COOKIES_KEY)
            .map_err(context(OP, GLOBAL_COOKIES_KEY))?;
        match found {
            Some(data) => serde_json::from_slice(&data).map_err(context(OP, GLOBAL_COOKIES_KEY)),
            None => Ok(HashMap::new()),
        }
    }

    pub fn save_global_cookies(
        &self,
        cookies: &HashMap<String, String>,
    ) -> Result<(), StorageError> {
        const OP: &str = "save cookies";
        let data = serde_json::to_vec(cookies).map_err(context(OP, GLOBAL_COOKIES_KEY))?;
        self.collections_tree
            .insert(GLOBAL_COOKIES_KEY, data)
            .map_err(context(OP, GLOBAL_COOKIES_KEY))?;
        // Flush like every other save: without it a crash loses the cookie jar.
        self.collections_tree
            .flush()
            .map_err(context(OP, GLOBAL_COOKIES_KEY))?;
        Ok(())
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
            accept_invalid_certs: false,
            id: id.to_string(),
            name: format!("env {id}"),
            variables: vec![EnvVariable {
                key: "base".to_string(),
                value: "http://x".to_string(),
                enabled: true,
            }],
        }
    }

    fn request(id: &str) -> ApiRequest {
        ApiRequest {
            id: id.to_string(),
            name: format!("req {id}"),
            url: "http://x".to_string(),
            method: HttpMethod::GET,
            headers: HashMap::new(),
            query_params: HashMap::new(),
            body: RequestBody {
                body_type: BodyType::None,
                content: None,
            },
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
    fn global_cookies_default_empty_then_round_trip() {
        let t = temp_storage();
        assert!(t.storage.get_global_cookies().unwrap().is_empty());
        let cookies = HashMap::from([("sid".to_string(), "1".to_string())]);
        t.storage.save_global_cookies(&cookies).unwrap();
        assert_eq!(t.storage.get_global_cookies().unwrap(), cookies);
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
            .insert(GLOBAL_COOKIES_KEY, b"[]".to_vec())
            .unwrap();

        let err = t.storage.get_global_cookies().unwrap_err();

        assert!(
            err.to_string()
                .starts_with("load cookies \"global_cookies\": ")
        );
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
        assert!(t.storage.get_global_cookies().unwrap().is_empty());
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
    fn a_collection_saved_with_the_old_script_fields_still_loads() {
        let store = temp_storage();
        // As saved by a version that still had `pre_script`/`post_script`.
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
