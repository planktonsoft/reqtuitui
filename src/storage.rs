use crate::models::{ApiRequest, Collection, Environment};
use sled::{Db, IVec, Tree};
use std::{collections::HashMap, error::Error};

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
    pub fn new(path: &str) -> Result<Self, sled::Error> {
        let db = sled::open(path)?;

        // Create isolated namespaces (trees) for different data types
        let requests_tree = db.open_tree(b"requests")?;
        let collections_tree = db.open_tree(b"collections")?;
        let environments_tree = db.open_tree(b"environments")?;

        Ok(Self {
            _db: db,
            requests_tree,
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

    #[allow(
        dead_code,
        reason = "kept for environment lookup by id; nothing calls it yet"
    )]
    pub fn get_environment(&self, id: &str) -> Result<Option<Environment>, Box<dyn Error>> {
        if let Some(bytes) = self.environments_tree.get(id.as_bytes())? {
            Ok(Some(serde_json::from_slice(&bytes)?))
        } else {
            Ok(None)
        }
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

    /// Serializes an ApiRequest to JSON and saves it to sled
    #[allow(
        dead_code,
        reason = "kept for a planned request history view; nothing calls it yet"
    )]
    pub fn save_request(&self, request: &ApiRequest) -> Result<(), Box<dyn Error>> {
        // We use the request's unique ID as the key
        let key = request.id.as_bytes();

        // Convert the Rust struct into a JSON byte vector
        let value = serde_json::to_vec(request)?;

        // Insert the key-value pair into the database
        self.requests_tree.insert(key, value)?;

        // Ensure the data is flushed to disk safely
        self.requests_tree.flush()?;

        Ok(())
    }

    /// Retrieves an ApiRequest by its ID and deserializes it back into a Rust struct
    #[allow(
        dead_code,
        reason = "kept for a planned request history view; nothing calls it yet"
    )]
    pub fn get_request(&self, id: &str) -> Result<Option<ApiRequest>, Box<dyn Error>> {
        let result = self.requests_tree.get(id.as_bytes())?;

        match result {
            Some(bytes) => {
                // Convert the bytes back into our ApiRequest struct
                let request: ApiRequest = serde_json::from_slice(&bytes)?;
                Ok(Some(request))
            }
            None => Ok(None),
        }
    }

    /// Fetches all saved requests (great for a sidebar history view)
    #[allow(
        dead_code,
        reason = "kept for a planned request history view; nothing calls it yet"
    )]
    pub fn get_all_requests(&self) -> Result<Vec<ApiRequest>, Box<dyn Error>> {
        let mut requests = Vec::new();

        // Iterate through all key-value pairs in the database
        for item in self.requests_tree.iter() {
            let (_, value) = item?;
            let request: ApiRequest = serde_json::from_slice(&value)?;
            requests.push(request);
        }
        Ok(requests)
    }

    #[allow(
        dead_code,
        reason = "kept for a planned request history view; nothing calls it yet"
    )]
    pub fn delete_request(&self, id: &str) -> Result<Option<IVec>, Box<dyn Error>> {
        Ok(self.requests_tree.remove(id.as_bytes())?)
    }

    pub fn get_global_cookies(&self) -> Result<HashMap<String, String>, Box<dyn Error>> {
        if let Some(data) = self.collections_tree.get("global_cookies")? {
            Ok(serde_json::from_slice(&data)?)
        } else {
            Ok(HashMap::new())
        }
    }

    pub fn save_global_cookies(
        &self,
        cookies: &HashMap<String, String>,
    ) -> Result<(), Box<dyn Error>> {
        let data = serde_json::to_vec(cookies)?;
        self.collections_tree.insert("global_cookies", data)?;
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
            pre_script: None,
            post_script: None,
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
}
