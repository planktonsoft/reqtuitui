use crate::models::{Collection, Environment};
use sled::{Db, Tree};
use std::{collections::HashMap, error::Error};

pub struct StorageManager {
    _db: Db, // Keep the root db alive
    collections_tree: Tree,
    environments_tree: Tree,
}

impl StorageManager {
    /// Opens or creates a new sled database at the given path
    pub fn new(path: &str) -> Result<Self, sled::Error> {
        let db = sled::open(path)?;

        // Create isolated namespaces (trees) for different data types
        let collections_tree = db.open_tree(b"collections")?;
        let environments_tree = db.open_tree(b"environments")?;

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
